//! The classic windows, stacked and docked in one OS window: what they show and what a click
//! on them does. No window system here, so all of it runs in tests.
//!
//! The core's [`State`] comes in, [`Action`]s go out: a [`Command`] for the core, or window
//! chrome for the OS window (move, minimise, close). Window chrome (which windows are open,
//! windowshade) stays here and never goes into the control API (AGENTS.md).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::chrome::Layout;
use dsdamp_control::file_info::FileInfo;
use dsdamp_control::{
    Command, EQ_BANDS, Encoding, Event, OutputList, Preset, Repeat, State, Status, TrackInfo, VOLUME_MIN_DB,
    dsd_name, find,
};
use dsdamp_skin::vis::{Analyzer, VisMode};
use dsdamp_skin::{Frame, Skin, eq_window, main_window, playlist_window};

use crate::output_menu::{self, OutputMenu};
use crate::picker::{Kind, Outcome};
use crate::popup::{self, Popup, Reply};

/// The marquee's scroll speed, in pixels per second.
const SCROLL_PX_PER_S: f64 = 28.0;

/// How long a message replaces the title.
const MESSAGE_TIME: Duration = Duration::from_secs(4);

/// Two presses on one playlist row within this time play it.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

/// How far the arrow keys seek.
const SEEK_STEP: Duration = Duration::from_secs(5);

/// How far the volume keys move the slider (Winamp's slider has 28 steps).
const VOLUME_STEP: f32 = 1.0 / 27.0;

/// The equalizer presets the Presets button steps through, in order.
const PRESETS: [(Preset, &str); 5] = [
    (Preset::Flat, "FLAT"),
    (Preset::Rock, "ROCK"),
    (Preset::Pop, "POP"),
    (Preset::Jazz, "JAZZ"),
    (Preset::Classical, "CLASSICAL"),
];

/// Keys the windows act on, already translated from the OS keyboard. Winamp's keys:
/// Z previous, X play, C pause, V stop, B next, L open, arrows for volume and seeking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// Z.
    Previous,
    /// X.
    Play,
    /// C.
    Pause,
    /// V.
    Stop,
    /// B.
    Next,
    /// Up arrow.
    VolumeUp,
    /// Down arrow.
    VolumeDown,
    /// Left arrow.
    Back,
    /// Right arrow.
    Forward,
    /// M: mute on or off.
    Mute,
    /// Delete: remove the selected playlist entries.
    Delete,
    /// Enter: play the selected playlist entry.
    Enter,
    /// Ctrl+A: select every playlist entry.
    SelectAll,
    /// U: open or close the menu of outputs.
    Outputs,
    /// Escape: close the menu of outputs.
    Escape,

    /// L: open files.
    OpenFiles,
    /// Shift+L: open a folder.
    OpenFolder,
    /// Ctrl+O: open a playlist.
    OpenPlaylist,
    /// J: search the playlist and jump to an entry.
    Jump,
    /// Alt+3 or F3: File Info.
    Info,
}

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
    /// Show this file dialog, then hand its outcome to [`Ui::picked`].
    Pick(Kind),
    /// Read what this file holds, on another thread, then hand it to [`Ui::info_read`].
    ReadInfo(PathBuf),
    /// The popup was opened or asked for again: bring its OS window to the front.
    ShowPopup,
    /// Start moving the popup's OS window with the pointer.
    DragPopup,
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
    /// A slider's value while it is dragged (volume 0..1, balance -1..1, EQ in dB).
    slide: Option<f32>,
    selected: BTreeSet<usize>,
    /// The playlist row a press started on, while it may be dragged to a new place.
    moving: Option<usize>,
    /// The last press on a playlist row, for double clicks.
    last_row_press: Option<(usize, Duration)>,
    ctrl: bool,
    shift: bool,
    playlist_top: usize,
    /// An open playlist menu and the item under the pointer.
    menu: Option<(playlist_window::Menu, Option<usize>)>,
    /// The open menu of outputs.
    outputs: Option<OutputMenu>,
    /// Starts looking for outputs. Tests put a list of their own here.
    find_outputs: fn() -> OutputList,
    show_remaining: bool,
    vis_mode: VisMode,
    analyzer: Analyzer,
    wave: Vec<f32>,
    preset: usize,
    marquee: f64,
    message: Option<(String, Duration)>,
    /// Jump to File or File Info, in an OS window of its own.
    popup: Option<Popup>,
    /// A file dialog is open; its choice is added to the queue (`true`) or replaces it.
    picking: Option<bool>,
    /// Time since the windows opened.
    now: Duration,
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
            slide: None,
            selected: BTreeSet::new(),
            moving: None,
            last_row_press: None,
            ctrl: false,
            shift: false,
            playlist_top: 0,
            menu: None,
            outputs: None,
            find_outputs: OutputList::discover,
            show_remaining: false,
            vis_mode: VisMode::Analyzer,
            analyzer: Analyzer::default(),
            wave: Vec::new(),
            preset: 0,
            marquee: 0.0,
            message: None,
            popup: None,
            picking: None,
            now: Duration::ZERO,
        }
    }

    /// Which windows are open and rolled up.
    pub fn layout(&self) -> Layout {
        Layout {
            main_shade: self.main_shade,
            equalizer: self.show_eq,
            equalizer_shade: self.eq_shade,
            playlist: self.show_playlist,
            playlist_shade: self.playlist_shade,
        }
    }

    /// Opens, closes and rolls up the windows as `layout` says.
    pub fn set_layout(&mut self, layout: Layout) {
        self.main_shade = layout.main_shade;
        self.show_eq = layout.equalizer;
        self.eq_shade = layout.equalizer_shade;
        self.show_playlist = layout.playlist;
        self.playlist_shade = layout.playlist_shade;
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
        let menu = if self.outputs.is_some() { output_menu::MIN_HEIGHT } else { 0 };
        (main_window::WIDTH, menu.max(h))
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
        let label = match &t.artist {
            Some(a) if !a.is_empty() => format!("{a} - {}", t.title),
            _ => t.title.clone(),
        };
        let note = format_note(t).map_or(String::new(), |f| format!(" [{f}]"));
        format!("{n}{label} ({}){note}", clock(t.duration()))
    }

    fn slid(&self, c: Press) -> Option<f32> {
        (self.press == Some(c)).then_some(self.slide).flatten()
    }

    fn volume(&self) -> f32 {
        self.slid(Press::Main(main_window::Control::Volume))
            .or(self.slid(Press::Eq(eq_window::Control::Volume)))
            .unwrap_or_else(|| volume_frac(self.state.volume_db))
    }

    fn balance(&self) -> f32 {
        self.slid(Press::Main(main_window::Control::Balance))
            .or(self.slid(Press::Eq(eq_window::Control::Balance)))
            .unwrap_or(self.state.balance)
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
            show_remaining: self.show_remaining,
            kbps: track.and_then(|t| t.bit_rate_bps).map(|b| u32::try_from(b / 1000).unwrap_or(u32::MAX)),
            // The source rate, when two kHz digits can show it. The title says the rest.
            khz: track.and_then(|t| match t.encoding {
                Encoding::Pcm { rate } if rate < 100_000 => Some(rate / 1000),
                _ => None,
            }),
            stereo: track.map(|t| t.channels >= 2),
            volume: self.volume(),
            balance: self.balance(),
            seeking: self.seeking,
            shuffle: self.state.shuffle,
            repeat: self.state.repeat != Repeat::Off,
            eq_open: self.show_eq,
            playlist_open: self.show_playlist,
            focused: self.focused,
            shade: self.main_shade,
            pressed: match self.press {
                Some(Press::Main(c)) => Some(c),
                _ => None,
            },
            vis_mode: self.vis_mode,
            analyzer: self.analyzer.clone(),
            wave: self.wave.clone(),
            blink_on: true,
        }
    }

    fn eq_view(&self) -> eq_window::View {
        let eq = &self.state.equalizer;
        let mut bands = [0.0; 10];
        for (i, b) in bands.iter_mut().enumerate().take(EQ_BANDS) {
            *b = self.slid(Press::Eq(eq_window::Control::Band(i))).unwrap_or(eq.bands_db[i]);
        }
        eq_window::View {
            on: eq.on,
            preamp: self.slid(Press::Eq(eq_window::Control::Preamp)).unwrap_or(eq.preamp_db),
            bands,
            volume: self.volume(),
            balance: self.balance(),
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
            .map(|p| {
                if let Some(meta) = self.state.queue_meta.get(p) {
                    let title = match &meta.artist {
                        Some(a) if !a.is_empty() => format!("{a} - {}", meta.title),
                        _ => meta.title.clone(),
                    };
                    playlist_window::Track { title, length: clock(meta.duration) }
                } else {
                    let name = p
                        .file_stem()
                        .map_or_else(|| p.display().to_string(), |s| s.to_string_lossy().into_owned());
                    playlist_window::Track { title: name, length: String::new() }
                }
            })
            .collect();
        let mut v = playlist_window::View {
            width: playlist_window::MIN_WIDTH,
            height: 232,
            tracks,
            current: self.state.index,
            selected: self.selected.clone(),
            top: self.playlist_top,
            menu: self.menu,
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
        if let Some(menu) = &self.outputs {
            let below = self.parts().last().map_or(0, |(_, y, h)| y + i32::try_from(*h).unwrap_or(0));
            let (w, h) = (i32::try_from(w).unwrap_or(0), i32::try_from(h).unwrap_or(0));
            frame.fill(0, below, w, h - below, dsdamp_skin::frame::argb([0, 0, 0]));
            menu.draw(frame, &self.state);
        }
    }

    /// The core's news.
    pub fn event(&mut self, event: Event) {
        match event {
            Event::State(s) => {
                if s.index != self.state.index {
                    self.marquee = 0.0;
                }
                let len = s.queue.len();
                self.selected.retain(|i| *i < len);
                self.position = s.position;
                if let Some(popup) = &mut self.popup {
                    if s.queue != self.state.queue || s.queue_meta != self.state.queue_meta {
                        popup.queue_changed(&self.state, &s);
                    }
                }
                if s.output_id != self.state.output_id {
                    self.say(format!("OUTPUT: {}", s.renderer));
                }
                self.state = s;
            }
            Event::Position(p) => self.position = p,
            Event::TrackFailed { path, error } => {
                let name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                self.say(format!("CAN'T PLAY {name}: {error}"));
            }
            Event::OutputLost { error } => self.say(format!("OUTPUT LOST: {error}")),
            Event::OutputSwitchFailed { error, .. } => self.say(format!("CAN'T CHANGE OUTPUT: {error}")),
            _ => {}
        }
    }

    /// Opens or closes the menu of outputs.
    fn toggle_outputs(&mut self) -> Vec<Action> {
        self.outputs = match self.outputs {
            Some(_) => None,
            None => {
                let mut menu = OutputMenu::new((self.find_outputs)());
                menu.poll(&self.state);
                Some(menu)
            }
        };
        vec![Action::Resize]
    }

    /// Moves playback to the highlighted output, if there is one, and closes the menu.
    fn choose_output(&mut self) -> Vec<Action> {
        let Some(id) = self.outputs.as_ref().and_then(OutputMenu::chosen).cloned() else { return Vec::new() };
        self.outputs = None;
        if id.to_string() != self.state.output_id {
            self.say("CHANGING OUTPUT...".into());
        }
        vec![Action::Send(id.switch()), Action::Resize]
    }

    /// The pointer moved to layout point `(x, y)`. Returns whether to redraw.
    pub fn hover(&mut self, x: i32, y: i32) -> bool {
        let (_, h) = self.size();
        self.outputs.as_mut().is_some_and(|menu| menu.hover(x, y, &self.state, h))
    }

    /// Whether the main window shows the visualiser now, so the window should feed it.
    pub fn wants_visualiser(&self) -> bool {
        self.vis_mode != VisMode::Off && self.state.status == Status::Playing && !self.main_shade
    }

    /// The core's visualiser: band `levels` (0..1, low first) and interleaved `samples`.
    pub fn visualiser(&mut self, levels: &[f32], samples: &[f32], channels: u16) {
        let bars = self.analyzer.bars.len();
        let mut spread = vec![0.0; bars];
        if let Some(last) = levels.len().checked_sub(1) {
            for (i, bar) in spread.iter_mut().enumerate() {
                // Stretch the core's bands over the analyzer's bars.
                let at = i as f32 * last as f32 / (bars - 1).max(1) as f32;
                let lo = at.floor() as usize;
                let hi = (lo + 1).min(last);
                let f = at - lo as f32;
                *bar = levels[lo] * (1.0 - f) + levels[hi] * f;
            }
        }
        self.analyzer.update(&spread);
        let step = usize::from(channels.max(1));
        self.wave = samples.iter().step_by(step).copied().collect();
    }

    /// Time passed: scrolls the title, ages the message and lets the analyzer fall.
    /// Returns whether to redraw.
    pub fn tick(&mut self, dt: Duration) -> bool {
        self.now += dt;
        let mut redraw = self.outputs.as_mut().is_some_and(|menu| menu.poll(&self.state));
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
        if !self.wants_visualiser() {
            self.wave.clear();
            if self.analyzer.bars.iter().chain(&self.analyzer.peaks).any(|b| *b > 0.0) {
                self.analyzer.decay();
                redraw = true;
            }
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

    /// Ctrl and Shift, for selecting playlist rows.
    pub fn modifiers(&mut self, ctrl: bool, shift: bool) {
        (self.ctrl, self.shift) = (ctrl, shift);
    }

    fn hit(&self, x: i32, y: i32) -> Option<Press> {
        let (part, x, y) = self.at(x, y)?;
        match part {
            Part::Main => main_window::hit(x, y, self.main_shade).map(Press::Main),
            Part::Eq => eq_window::hit(x, y, self.eq_shade).map(Press::Eq),
            Part::Playlist => playlist_window::hit(&self.playlist_view(), x, y).map(Press::Playlist),
        }
    }

    /// The top of a window part, in layout pixels.
    fn top(&self, part: Part) -> i32 {
        self.parts().into_iter().find(|(p, _, _)| *p == part).map_or(0, |(_, y, _)| y)
    }

    /// A slider's value at layout point `(x, y)` for the slider `p`.
    fn slider_at(&self, p: Press, x: i32, y: i32) -> Option<f32> {
        use eq_window::Control as E;
        use main_window::Control as M;
        let y = y - self.top(match p {
            Press::Main(_) => Part::Main,
            Press::Eq(_) => Part::Eq,
            Press::Playlist(_) => Part::Playlist,
        });
        match p {
            Press::Main(M::Volume) => Some(main_window::volume_at(x)),
            Press::Main(M::Balance) => Some(main_window::balance_at(x)),
            Press::Eq(E::Volume) => Some(((x - 61 - 2) as f32 / 94.0).clamp(0.0, 1.0)),
            Press::Eq(E::Balance) => {
                let b = ((x - 164 - 2) as f32 / 40.0).clamp(0.0, 1.0) * 2.0 - 1.0;
                Some(if b.abs() < 0.08 { 0.0 } else { b })
            }
            Press::Eq(E::Preamp | E::Band(_)) => Some(eq_window::db_at(y)),
            _ => None,
        }
    }

    /// The command for slider `p` at `value`.
    fn slider_command(p: Press, value: f32) -> Option<Command> {
        use eq_window::Control as E;
        use main_window::Control as M;
        match p {
            Press::Main(M::Volume) | Press::Eq(E::Volume) => Some(Command::SetVolume(volume_db(value))),
            Press::Main(M::Balance) | Press::Eq(E::Balance) => Some(Command::SetBalance(value)),
            Press::Eq(E::Preamp) => Some(Command::SetPreamp(value)),
            Press::Eq(E::Band(b)) => Some(Command::SetEqBand { band: u8::try_from(b).ok()?, db: value }),
            _ => None,
        }
    }

    /// Moves slider `p` to `value`, sending a command when the value changed.
    fn slide_to(&mut self, p: Press, value: f32) -> Vec<Action> {
        if self.slide == Some(value) {
            return Vec::new();
        }
        self.slide = Some(value);
        Self::slider_command(p, value).map(|c| vec![Action::Send(c)]).unwrap_or_default()
    }

    /// The pointer went down at layout point `(x, y)`.
    pub fn press(&mut self, x: i32, y: i32) -> Vec<Action> {
        use playlist_window::Control as P;
        let (_, height) = self.size();
        if let Some(menu) = &self.outputs {
            if menu.contains(x, y, &self.state, height) {
                self.hover(x, y);
                return Vec::new();
            }
            return self.toggle_outputs();
        }
        let hit = self.hit(x, y);
        if let Some((menu, _)) = self.menu {
            if hit != Some(Press::Playlist(P::Menu(menu))) {
                self.menu = None;
            }
        }
        self.press = hit;
        match hit {
            Some(
                Press::Main(main_window::Control::TitleBar)
                | Press::Eq(eq_window::Control::TitleBar)
                | Press::Playlist(P::TitleBar),
            ) => {
                self.press = None;
                vec![Action::DragWindow]
            }
            Some(Press::Main(main_window::Control::Options | main_window::Control::Clutter('o'))) => {
                self.toggle_outputs()
            }
            Some(Press::Main(main_window::Control::Clutter('i'))) => self.info(false),
            Some(Press::Main(main_window::Control::Position)) if self.duration().is_some() => {
                self.seeking = Some(main_window::position_at(x, self.main_shade));
                Vec::new()
            }
            Some(p) if self.slider_at(p, x, y).is_some() => {
                if !self.state.gain_applied {
                    self.say("VOLUME AND EQ APPLY TO PCM OUTPUT ONLY".into());
                }
                self.slide = None;
                let v = self.slider_at(p, x, y).unwrap_or_default();
                self.slide_to(p, v)
            }
            Some(Press::Playlist(P::Track(i))) => self.press_row(i),
            Some(Press::Playlist(P::Scroll)) => {
                self.drag(x, y);
                Vec::new()
            }
            Some(Press::Playlist(P::Menu(m))) => {
                let open = self.menu.map(|(open, _)| open);
                self.menu = Some((m, self.menu_item(m, y)));
                if open == Some(m) { self.menu_pick() } else { Vec::new() }
            }
            _ => Vec::new(),
        }
    }

    fn press_row(&mut self, i: usize) -> Vec<Action> {
        if self.shift {
            let from = self.selected.first().copied().unwrap_or(i);
            self.selected = (from.min(i)..=from.max(i)).collect();
        } else if self.ctrl {
            if !self.selected.remove(&i) {
                self.selected.insert(i);
            }
        } else {
            if !self.selected.contains(&i) {
                self.selected = BTreeSet::from([i]);
            }
            self.moving = Some(i);
        }
        let double = matches!(self.last_row_press, Some((r, t)) if r == i && self.now - t <= DOUBLE_CLICK);
        self.last_row_press = Some((i, self.now));
        if double {
            self.last_row_press = None;
            self.moving = None;
            return vec![Action::Send(Command::PlayIndex(i))];
        }
        Vec::new()
    }

    /// The item of open menu `m` under window y `y` (layout pixels).
    fn menu_item(&self, m: playlist_window::Menu, y: i32) -> Option<usize> {
        let h = i32::try_from(self.playlist_view().size().1).unwrap_or(0);
        playlist_window::menu_item(m, h, y - self.top(Part::Playlist))
    }

    /// Runs the highlighted item of the open menu, if any, and closes it.
    fn menu_pick(&mut self) -> Vec<Action> {
        use playlist_window::Menu;
        let Some((menu, Some(item))) = self.menu else { return Vec::new() };
        self.menu = None;
        let len = self.state.queue.len();
        let remove = |set: Vec<usize>| {
            if set.is_empty() { Vec::new() } else { vec![Action::Send(Command::Remove(set))] }
        };
        match (menu, menu.items().get(item).copied().unwrap_or_default()) {
            (Menu::Remove, "PLAYLIST_REMOVE_ALL") | (Menu::List, "PLAYLIST_NEW_LIST") => {
                self.selected.clear();
                remove((0..len).collect())
            }
            (Menu::Remove, "PLAYLIST_CROP") => {
                let keep = std::mem::take(&mut self.selected);
                remove((0..len).filter(|i| !keep.contains(i)).collect())
            }
            (Menu::Remove, "PLAYLIST_REMOVE_SELECTED") => {
                remove(std::mem::take(&mut self.selected).into_iter().collect())
            }
            (Menu::Select, "PLAYLIST_SELECT_ALL") => {
                self.selected = (0..len).collect();
                Vec::new()
            }
            (Menu::Select, "PLAYLIST_SELECT_ZERO") => {
                self.selected.clear();
                Vec::new()
            }
            (Menu::Select, "PLAYLIST_INVERT_SELECTION") => {
                self.selected = (0..len).filter(|i| !self.selected.contains(i)).collect();
                Vec::new()
            }
            (Menu::Add, "PLAYLIST_ADD_FILE") => self.pick(Kind::Files, true),
            (Menu::Add, "PLAYLIST_ADD_DIR") => self.pick(Kind::Folder, true),
            (Menu::List, "PLAYLIST_LOAD_LIST") => self.pick(Kind::Playlist, false),
            (Menu::Misc, "PLAYLIST_FILE_INFO") => self.info(true),
            _ => {
                self.say("NOT AVAILABLE YET".into());
                Vec::new()
            }
        }
    }

    /// The pointer moved to layout point `(x, y)` with the button down.
    pub fn drag(&mut self, x: i32, y: i32) -> Vec<Action> {
        use playlist_window::Control as P;
        if self.outputs.is_some() {
            self.hover(x, y);
            return Vec::new();
        }
        if self.seeking.is_some() {
            self.seeking = Some(main_window::position_at(x, self.main_shade));
            return Vec::new();
        }
        match self.press {
            Some(p) if self.slide.is_some() => {
                let v = self.slider_at(p, x, y).unwrap_or_default();
                self.slide_to(p, v)
            }
            Some(Press::Playlist(P::Scroll)) => {
                let v = self.playlist_view();
                self.playlist_top = playlist_window::scroll_top_at(&v, y - self.top(Part::Playlist));
                Vec::new()
            }
            Some(Press::Playlist(P::Menu(m))) => {
                if let Some((open, hover)) = &mut self.menu {
                    if *open == m {
                        *hover = None;
                    }
                }
                let item = self.menu_item(m, y);
                if let Some((_, hover)) = &mut self.menu {
                    *hover = item;
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// The playlist row a pointer at `(x, y)` would drop on.
    fn row_at(&self, x: i32, y: i32) -> Option<usize> {
        match self.hit(x, y) {
            Some(Press::Playlist(playlist_window::Control::Track(j))) => Some(j),
            Some(Press::Playlist(playlist_window::Control::Empty)) => self.state.queue.len().checked_sub(1),
            _ => None,
        }
    }

    /// The pointer went up at layout point `(x, y)`: a click completes on the control it
    /// started on.
    pub fn release(&mut self, x: i32, y: i32) -> Vec<Action> {
        let press = self.press.take();
        let moving = self.moving.take();
        if self.outputs.is_some() {
            self.hover(x, y);
            return self.choose_output();
        }
        if self.slide.take().is_some() {
            return Vec::new();
        }
        if let Some(frac) = self.seeking.take() {
            let to = self.duration().map(|d| d.mul_f64(f64::from(frac.clamp(0.0, 1.0))));
            return to.map(|to| vec![Action::Send(Command::Seek(to))]).unwrap_or_default();
        }
        if let Some(from) = moving {
            return match self.row_at(x, y) {
                Some(to) if to != from => {
                    self.selected = BTreeSet::from([to]);
                    self.last_row_press = None;
                    vec![Action::Send(Command::Move { from, to })]
                }
                _ => Vec::new(),
            };
        }
        if let Some(Press::Playlist(playlist_window::Control::Menu(_))) = press {
            return self.menu_pick();
        }
        match press {
            Some(p) if Some(p) == self.hit(x, y) => self.click(p),
            _ => Vec::new(),
        }
    }

    fn click(&mut self, p: Press) -> Vec<Action> {
        use eq_window::Control as E;
        use main_window::Control as M;
        use playlist_window::{Control as P, Mini};
        let send = |c: Command| vec![Action::Send(c)];
        match p {
            Press::Main(M::Play) | Press::Playlist(P::Mini(Mini::Play)) => send(Command::Play),
            Press::Main(M::Pause) | Press::Playlist(P::Mini(Mini::Pause)) => send(Command::TogglePause),
            Press::Main(M::Stop) | Press::Playlist(P::Mini(Mini::Stop)) => send(Command::Stop),
            Press::Main(M::Next) | Press::Playlist(P::Mini(Mini::Next)) => send(Command::Next),
            Press::Main(M::Previous) | Press::Playlist(P::Mini(Mini::Previous)) => send(Command::Previous),
            Press::Main(M::Eject) | Press::Playlist(P::Mini(Mini::Eject)) => self.pick(Kind::Files, false),
            Press::Main(M::Shuffle) => {
                self.say(if self.state.shuffle { "SHUFFLE: OFF" } else { "SHUFFLE: ON" }.into());
                send(Command::ToggleShuffle)
            }
            Press::Main(M::Repeat) => {
                let next = match self.state.repeat {
                    Repeat::Off => "ALL",
                    Repeat::All => "ONE",
                    _ => "OFF",
                };
                self.say(format!("REPEAT: {next}"));
                send(Command::CycleRepeat)
            }
            Press::Main(M::Time) => {
                self.show_remaining = !self.show_remaining;
                Vec::new()
            }
            Press::Main(M::Vis) => {
                self.vis_mode = match self.vis_mode {
                    VisMode::Analyzer => VisMode::Oscilloscope,
                    VisMode::Oscilloscope => VisMode::Off,
                    VisMode::Off => VisMode::Analyzer,
                };
                Vec::new()
            }
            Press::Main(M::Close) => vec![Action::Close],
            Press::Main(M::Minimize) => vec![Action::Minimize],
            Press::Main(M::Shade) => {
                self.main_shade = !self.main_shade;
                vec![Action::Resize]
            }
            Press::Main(M::Equalizer) | Press::Eq(E::Close) => {
                self.show_eq = !self.show_eq;
                vec![Action::Resize]
            }
            Press::Main(M::Playlist) | Press::Playlist(P::Close) => {
                self.show_playlist = !self.show_playlist;
                vec![Action::Resize]
            }
            Press::Eq(E::Shade) => {
                self.eq_shade = !self.eq_shade;
                vec![Action::Resize]
            }
            Press::Playlist(P::Shade) => {
                self.playlist_shade = !self.playlist_shade;
                vec![Action::Resize]
            }
            Press::Eq(E::On) => send(Command::SetEqEnabled(!self.state.equalizer.on)),
            Press::Eq(E::Presets) => {
                let (preset, name) = PRESETS[self.preset % PRESETS.len()];
                self.preset = (self.preset + 1) % PRESETS.len();
                self.say(format!("EQ PRESET: {name}"));
                send(Command::SetEqPreset(preset))
            }
            Press::Eq(E::Auto) => {
                self.say("NOT IN THE CONTROL API YET".into());
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// A key went down.
    pub fn key(&mut self, key: Key) -> Vec<Action> {
        let send = |c: Command| vec![Action::Send(c)];
        let (_, height) = self.size();
        if let Some(menu) = &mut self.outputs {
            match key {
                Key::VolumeUp | Key::VolumeDown => {
                    menu.step(key == Key::VolumeDown, &self.state, height);
                    return Vec::new();
                }
                Key::Enter => return self.choose_output(),
                Key::Escape => return self.toggle_outputs(),
                _ => {}
            }
        }
        match key {
            Key::Outputs => self.toggle_outputs(),
            Key::Escape => Vec::new(),
            Key::Previous => send(Command::Previous),
            Key::Play => send(Command::Play),
            Key::Pause => send(Command::TogglePause),
            Key::Stop => send(Command::Stop),
            Key::Next => send(Command::Next),
            Key::VolumeUp | Key::VolumeDown => {
                let step = if key == Key::VolumeUp { VOLUME_STEP } else { -VOLUME_STEP };
                let v = (volume_frac(self.state.volume_db) + step).clamp(0.0, 1.0);
                send(Command::SetVolume(volume_db(v)))
            }
            Key::Back | Key::Forward => {
                let Some(d) = self.duration() else { return Vec::new() };
                let to = if key == Key::Back {
                    self.position.saturating_sub(SEEK_STEP)
                } else {
                    (self.position + SEEK_STEP).min(d)
                };
                send(Command::Seek(to))
            }
            Key::Mute => {
                self.say(if self.state.muted { "MUTE: OFF" } else { "MUTE: ON" }.into());
                send(Command::SetMute(!self.state.muted))
            }
            Key::Delete => {
                let set: Vec<usize> = std::mem::take(&mut self.selected).into_iter().collect();
                if set.is_empty() { Vec::new() } else { send(Command::Remove(set)) }
            }
            Key::Enter => self.selected.first().map(|i| send(Command::PlayIndex(*i))).unwrap_or_default(),
            Key::SelectAll => {
                self.selected = (0..self.state.queue.len()).collect();
                Vec::new()
            }
            Key::OpenFiles => self.pick(Kind::Files, false),
            Key::OpenFolder => self.pick(Kind::Folder, false),
            Key::OpenPlaylist => self.pick(Kind::Playlist, false),
            Key::Jump => {
                self.popup = Some(Popup::jump(&self.state));
                vec![Action::ShowPopup]
            }
            Key::Info => self.info(true),
        }
    }

    /// Opens File Info: about the first selected playlist entry if `selected` says so and there
    /// is one, otherwise about the track that plays.
    fn info(&mut self, selected: bool) -> Vec<Action> {
        let entry = self.selected.first().filter(|_| selected).and_then(|i| self.state.queue.get(*i));
        let playing = self.state.track.as_ref().map(|t| &t.path);
        match entry {
            Some(path) if Some(path) != playing => {
                self.popup = Some(Popup::file(path.clone()));
                vec![Action::ReadInfo(path.clone()), Action::ShowPopup]
            }
            _ => {
                self.popup = Some(Popup::playing());
                vec![Action::ShowPopup]
            }
        }
    }

    /// The answer to [`Action::ReadInfo`].
    pub fn info_read(&mut self, path: &Path, result: Result<FileInfo, String>) {
        if let Some(popup) = &mut self.popup {
            popup.read(path, result);
        }
    }

    /// The open popup's title and its size in layout pixels.
    pub fn popup(&self) -> Option<(&'static str, (u32, u32))> {
        self.popup.as_ref().map(|p| (p.title(), p.size(&self.state)))
    }

    /// Closes the popup.
    pub fn close_popup(&mut self) {
        self.popup = None;
    }

    /// Draws the popup into `frame` (whose scale is kept).
    pub fn render_popup(&self, frame: &mut Frame, focused: bool) {
        if let Some(popup) = &self.popup {
            popup.render(frame, &self.skin, &self.state, focused);
        }
    }

    /// The pointer went down in the popup at its layout point `(x, y)`.
    pub fn press_popup(&mut self, x: i32, y: i32) -> Vec<Action> {
        let reply = self.popup.as_mut().map(|p| p.press(x, y, self.now, &self.skin, &self.state));
        self.popup_reply(reply)
    }

    /// The pointer went up in the popup at its layout point `(x, y)`.
    pub fn release_popup(&mut self, x: i32, y: i32) -> Vec<Action> {
        let reply = self.popup.as_mut().map(|p| p.release(x, y, &self.skin, &self.state));
        self.popup_reply(reply)
    }

    /// A key went down in the popup.
    pub fn key_popup(&mut self, key: popup::Key) -> Vec<Action> {
        let reply = self.popup.as_mut().map(|p| p.key(key, &self.state));
        self.popup_reply(reply)
    }

    /// Text was typed in the popup.
    pub fn type_popup(&mut self, text: &str) {
        if let Some(popup) = &mut self.popup {
            popup.text(text, &self.state);
        }
    }

    /// The mouse wheel over the popup.
    pub fn wheel_popup(&mut self, rows: i32) {
        if let Some(popup) = &mut self.popup {
            popup.wheel(rows);
        }
    }

    fn popup_reply(&mut self, reply: Option<Reply>) -> Vec<Action> {
        match reply {
            None | Some(Reply::Stay) => Vec::new(),
            Some(Reply::Drag) => vec![Action::DragPopup],
            Some(Reply::Close) => {
                self.popup = None;
                Vec::new()
            }
            Some(Reply::Play(command)) => {
                self.popup = None;
                vec![Action::Send(command)]
            }
        }
    }

    /// The main window's title for the desktop: the song, when there is one.
    pub fn window_title(&self) -> String {
        let song = self.state.track.as_ref().and(self.state.index).and_then(|i| find::label(&self.state, i));
        song.map_or_else(|| "dsdamp".to_owned(), |song| format!("{song} - dsdamp"))
    }

    /// Asks for a file dialog, one at a time. `enqueue` adds the choice to the queue instead of
    /// replacing it.
    fn pick(&mut self, kind: Kind, enqueue: bool) -> Vec<Action> {
        if self.picking.is_some() {
            self.say("A FILE DIALOG IS ALREADY OPEN".into());
            return Vec::new();
        }
        self.picking = Some(enqueue);
        vec![Action::Pick(kind)]
    }

    /// The file dialog closed.
    pub fn picked(&mut self, outcome: Outcome) -> Vec<Action> {
        let Some(enqueue) = self.picking.take() else { return Vec::new() };
        match outcome {
            Outcome::Chosen(paths) if enqueue => vec![Action::Send(Command::Enqueue(paths))],
            Outcome::Chosen(paths) => vec![Action::Send(Command::Open(paths))],
            Outcome::Cancelled => Vec::new(),
            // Short enough to read without scrolling; the window prints the reason.
            Outcome::Failed(_) => {
                self.say("NO FILE DIALOG: DROP FILES".into());
                Vec::new()
            }
        }
    }

    /// The mouse wheel over the windows: scrolls the playlist by `rows`.
    pub fn wheel(&mut self, rows: i32) {
        let (_, height) = self.size();
        if let Some(menu) = &mut self.outputs {
            menu.scroll(rows, height);
            return;
        }
        let v = self.playlist_view();
        let top = i64::try_from(v.top).unwrap_or(0) + i64::from(rows);
        self.playlist_top = usize::try_from(top.max(0)).unwrap_or(0).min(v.max_top());
    }

    /// Files dropped on the window at layout point `(x, y)`: on the playlist they are added
    /// to the queue, anywhere else they replace it.
    pub fn drop_files(&mut self, files: Vec<std::path::PathBuf>, x: i32, y: i32) -> Vec<Action> {
        if files.is_empty() {
            return Vec::new();
        }
        let on_playlist = matches!(self.at(x, y), Some((Part::Playlist, _, _)));
        if on_playlist && !self.state.queue.is_empty() {
            vec![Action::Send(Command::Enqueue(files))]
        } else {
            vec![Action::Send(Command::Open(files))]
        }
    }
}

/// Slider position (0..1) to engine decibels: an amplitude-squared law, so the middle of
/// the slider is -12 dB, and the bottom is the engine's floor.
fn volume_db(v: f32) -> f32 {
    if v <= 0.0 { VOLUME_MIN_DB } else { (40.0 * v.log10()).max(VOLUME_MIN_DB) }
}

/// Engine decibels to a slider position, the inverse of [`volume_db`].
fn volume_frac(db: f32) -> f32 {
    if db <= VOLUME_MIN_DB { 0.0 } else { 10f32.powf(db / 40.0).clamp(0.0, 1.0) }
}

/// What the main window's kHz digits can't show: the DSD rate, or PCM from 100 kHz.
fn format_note(t: &TrackInfo) -> Option<String> {
    match t.encoding {
        Encoding::Dsd { rate } => Some(dsd_name(rate)),
        Encoding::Pcm { rate } if rate >= 100_000 => {
            let k = f64::from(rate) / 1000.0;
            Some(if rate % 1000 == 0 { format!("{k:.0} KHZ") } else { format!("{k:.1} KHZ") })
        }
        _ => None,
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
        assert_eq!(ui.drop_files(files.clone(), 100, 50), vec![Action::Send(Command::Open(files.clone()))]);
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
    fn jump_and_info_open_in_a_popup() {
        let mut ui = ui();
        ui.event(Event::State(playing(3)));
        assert_eq!(ui.popup(), None);
        assert_eq!(ui.key(Key::Jump), vec![Action::ShowPopup]);
        assert_eq!(ui.popup().map(|(title, _)| title), Some("Jump to File"));
        ui.type_popup("2");
        // The queue changes under the search.
        ui.event(Event::State(playing(5)));
        assert_eq!(ui.key_popup(popup::Key::Enter), vec![Action::Send(Command::PlayIndex(2))]);
        assert_eq!(ui.popup(), None);

        // Nothing selected: the track that plays. The I of the clutterbar always asks for it.
        assert_eq!(ui.key(Key::Info), vec![Action::ShowPopup]);
        assert_eq!(ui.popup().map(|(title, _)| title), Some("File Info"));
        assert!(ui.key_popup(popup::Key::Escape).is_empty());
        ui.selected = BTreeSet::from([1]);
        assert_eq!(click(&mut ui, 12, 45), vec![Action::ShowPopup]);
        assert!(ui.popup().is_some());
        assert_eq!(ui.key(Key::Info), vec![Action::ReadInfo("/music/1.flac".into()), Action::ShowPopup]);
        ui.info_read(Path::new("/music/1.flac"), Err("gone".into()));
        let mut f = Frame::new(1, 1);
        f.set_scale(2);
        ui.render_popup(&mut f, true);
        assert_eq!(ui.popup().map(|(_, (w, h))| (w * 2, h * 2)), Some((f.width, f.height)));
        ui.close_popup();
        assert_eq!(ui.popup(), None);
    }

    #[test]
    fn seeking_waits_for_the_release_and_needs_a_track() {
        let mut ui = ui();
        // No track: the position bar does nothing.
        assert!(click(&mut ui, 100, 75).is_empty());
    }

    fn playing(queue: usize) -> State {
        let mut state = State::default();
        state.queue = (0..queue).map(|i| format!("/music/{i}.flac").into()).collect();
        (state.index, state.status) = (Some(0), Status::Playing);
        state
    }

    #[test]
    fn sliders_send_while_dragged() {
        let mut ui = ui();
        // Volume slider: x 107 to 175, y 57 to 70.
        let a = ui.press(110, 62);
        assert_eq!(a, vec![Action::Send(Command::SetVolume(VOLUME_MIN_DB))]);
        let a = ui.drag(200, 62);
        assert_eq!(a, vec![Action::Send(Command::SetVolume(0.0))]);
        // The same value again sends nothing; release sends nothing.
        assert!(ui.drag(210, 62).is_empty());
        assert!(ui.release(210, 62).is_empty());
        // Balance snaps to the centre.
        assert_eq!(click(&mut ui, 177 + 7 + 12, 62), vec![Action::Send(Command::SetBalance(0.0))]);
    }

    #[test]
    fn volume_law_round_trips() {
        assert_eq!(volume_db(1.0), 0.0);
        assert_eq!(volume_db(0.0), VOLUME_MIN_DB);
        assert!((volume_db(0.5) + 12.04).abs() < 0.01);
        for v in [0.1_f32, 0.5, 0.9] {
            assert!((volume_frac(volume_db(v)) - v).abs() < 1e-4);
        }
    }

    #[test]
    fn equalizer_controls() {
        let mut ui = ui();
        // The EQ window starts at y 116. ON at x 14..40, y 18..30.
        assert_eq!(click(&mut ui, 20, 116 + 22), vec![Action::Send(Command::SetEqEnabled(true))]);
        // Presets step through the core's curves.
        assert_eq!(click(&mut ui, 230, 116 + 22), vec![Action::Send(Command::SetEqPreset(Preset::Flat))]);
        assert_eq!(click(&mut ui, 230, 116 + 22), vec![Action::Send(Command::SetEqPreset(Preset::Rock))]);
        // The top of the first band is +12 dB, the middle 0.
        let a = ui.press(80, 116 + 38 + 2);
        assert_eq!(a, vec![Action::Send(Command::SetEqBand { band: 0, db: 12.0 })]);
        let a = ui.drag(80, 116 + 38 + 5 + 25);
        assert_eq!(a, vec![Action::Send(Command::SetEqBand { band: 0, db: 0.0 })]);
        assert!(ui.release(80, 116 + 38 + 5 + 25).is_empty());
        // Preamp.
        let a = click(&mut ui, 25, 116 + 38 + 60);
        assert_eq!(a, vec![Action::Send(Command::SetPreamp(-12.0))]);
    }

    #[test]
    fn shuffle_and_repeat_toggle() {
        let mut ui = ui();
        // Shuffle at x 164..211, repeat 210..238, y 89..104.
        assert_eq!(click(&mut ui, 180, 95), vec![Action::Send(Command::ToggleShuffle)]);
        assert_eq!(click(&mut ui, 225, 95), vec![Action::Send(Command::CycleRepeat)]);
    }

    #[test]
    fn playlist_rows_play_move_and_remove() {
        let mut ui = ui();
        ui.event(Event::State(playing(5)));
        // The playlist starts at y 232; rows start at y 23 inside it, 13 high.
        let row = |i: i32| 232 + 23 + 13 * i + 4;
        // Double click plays.
        assert!(click(&mut ui, 50, row(2)).is_empty());
        assert_eq!(click(&mut ui, 50, row(2)), vec![Action::Send(Command::PlayIndex(2))]);
        // Too slow is two single clicks.
        assert!(click(&mut ui, 50, row(1)).is_empty());
        ui.tick(Duration::from_secs(1));
        assert!(click(&mut ui, 50, row(1)).is_empty());
        // Drag a row to another place.
        assert!(ui.press(50, row(0)).is_empty());
        assert!(ui.drag(50, row(3)).is_empty());
        assert_eq!(ui.release(50, row(3)), vec![Action::Send(Command::Move { from: 0, to: 3 })]);
        // Shift selects a range; Delete removes it.
        ui.tick(Duration::from_secs(1));
        assert!(click(&mut ui, 50, row(1)).is_empty());
        ui.modifiers(false, true);
        assert!(click(&mut ui, 50, row(3)).is_empty());
        ui.modifiers(false, false);
        assert_eq!(ui.key(Key::Delete), vec![Action::Send(Command::Remove(vec![1, 2, 3]))]);
        assert!(ui.key(Key::Delete).is_empty());
        // Select all, then the Remove menu's "remove selected" (third item).
        ui.key(Key::SelectAll);
        let pl_h = 232;
        let menu_button = (43 + 5, 232 + pl_h - 30 + 5);
        let item_y = 232 + pl_h - 12 - 18 * 4 + 18 * 2 + 5;
        assert!(ui.press(menu_button.0, menu_button.1).is_empty());
        assert!(ui.drag(menu_button.0, item_y).is_empty());
        assert_eq!(
            ui.release(menu_button.0, item_y),
            vec![Action::Send(Command::Remove(vec![0, 1, 2, 3, 4]))]
        );
    }

    #[test]
    fn files_dropped_on_the_playlist_are_added() {
        let mut ui = ui();
        let files: Vec<std::path::PathBuf> = vec!["/music/x.dsf".into()];
        // An empty queue is replaced wherever the drop lands.
        assert_eq!(ui.drop_files(files.clone(), 50, 300), vec![Action::Send(Command::Open(files.clone()))]);
        ui.event(Event::State(playing(2)));
        assert_eq!(
            ui.drop_files(files.clone(), 50, 300),
            vec![Action::Send(Command::Enqueue(files.clone()))]
        );
        assert_eq!(ui.drop_files(files.clone(), 50, 50), vec![Action::Send(Command::Open(files))]);
    }

    /// Clicks Eject in the main window (x 136 to 158, y 89 to 105).
    fn eject(ui: &mut Ui) -> Vec<Action> {
        click(ui, 145, 97)
    }

    /// Picks item `item` (0 at the top) of three in the playlist menu whose button is at `x`.
    fn menu_of_three(ui: &mut Ui, x: i32, item: i32) -> Vec<Action> {
        let bottom = 232 + 232;
        assert!(ui.press(x, bottom - 25).is_empty());
        let y = bottom - 12 - 18 * 3 + 18 * item + 5;
        assert!(ui.drag(x, y).is_empty());
        ui.release(x, y)
    }

    #[test]
    fn eject_opens_what_the_dialog_returns() {
        let mut ui = ui();
        ui.event(Event::State(playing(2)));
        assert_eq!(eject(&mut ui), vec![Action::Pick(Kind::Files)]);
        let files: Vec<std::path::PathBuf> = vec!["/music/x.dsf".into(), "/music/list.m3u".into()];
        assert_eq!(ui.picked(Outcome::Chosen(files.clone())), vec![Action::Send(Command::Open(files))]);
    }

    #[test]
    fn the_add_menu_enqueues_and_the_list_menu_loads() {
        let mut ui = ui();
        let paths: Vec<std::path::PathBuf> = vec!["/music/album".into()];
        // Add: URL, folder, file. Adding never replaces or starts anything, even when empty.
        for (item, kind) in [(1, Kind::Folder), (2, Kind::Files)] {
            assert_eq!(menu_of_three(&mut ui, 19, item), vec![Action::Pick(kind)]);
            let sent = ui.picked(Outcome::Chosen(paths.clone()));
            assert_eq!(sent, vec![Action::Send(Command::Enqueue(paths.clone()))]);
        }
        assert!(menu_of_three(&mut ui, 19, 0).is_empty());
        assert!(ui.main_view().message.is_some_and(|m| m.contains("NOT AVAILABLE")));
        // List: new, save, load.
        assert_eq!(menu_of_three(&mut ui, 275 - 44 + 5, 2), vec![Action::Pick(Kind::Playlist)]);
        let sent = ui.picked(Outcome::Chosen(paths.clone()));
        assert_eq!(sent, vec![Action::Send(Command::Open(paths))]);
    }

    #[test]
    fn keys_open_dialogs() {
        for (key, kind) in [
            (Key::OpenFiles, Kind::Files),
            (Key::OpenFolder, Kind::Folder),
            (Key::OpenPlaylist, Kind::Playlist),
        ] {
            let mut ui = ui();
            assert_eq!(ui.key(key), vec![Action::Pick(kind)]);
        }
    }

    #[test]
    fn one_dialog_at_a_time() {
        let mut ui = ui();
        assert_eq!(ui.key(Key::OpenFolder), vec![Action::Pick(Kind::Folder)]);
        assert!(eject(&mut ui).is_empty());
        assert!(ui.main_view().message.is_some_and(|m| m.contains("ALREADY OPEN")));
        // Cancel does nothing, and the next one opens again.
        assert!(ui.picked(Outcome::Cancelled).is_empty());
        assert_eq!(eject(&mut ui), vec![Action::Pick(Kind::Files)]);
    }

    #[test]
    fn a_dialog_that_fails_is_shown() {
        let mut ui = ui();
        eject(&mut ui);
        assert!(ui.picked(Outcome::Failed("no zenity".into())).is_empty());
        assert_eq!(ui.main_view().message.as_deref(), Some("NO FILE DIALOG: DROP FILES"));
        assert_eq!(eject(&mut ui), vec![Action::Pick(Kind::Files)]);
    }

    #[test]
    fn keys_drive_the_core() {
        let mut ui = ui();
        assert_eq!(ui.key(Key::Play), vec![Action::Send(Command::Play)]);
        assert_eq!(ui.key(Key::Mute), vec![Action::Send(Command::SetMute(true))]);
        assert_eq!(
            ui.key(Key::VolumeDown),
            vec![Action::Send(Command::SetVolume(volume_db(1.0 - VOLUME_STEP)))]
        );
        // No track: seeking does nothing.
        assert!(ui.key(Key::Forward).is_empty());
    }

    #[test]
    fn the_visualiser_lights_and_falls() {
        let mut ui = ui();
        ui.event(Event::State(playing(1)));
        assert!(ui.wants_visualiser());
        ui.visualiser(&[1.0; 16], &[0.5, -0.5, 0.25, -0.25], 2);
        let v = ui.main_view();
        assert!(v.analyzer.bars.iter().all(|b| *b > 0.9));
        assert_eq!(v.wave, vec![0.5, 0.25]);
        ui.event(Event::State(State::default()));
        assert!(!ui.wants_visualiser());
        for _ in 0..100 {
            ui.tick(Duration::from_millis(40));
        }
        assert!(ui.main_view().analyzer.bars.iter().all(|b| *b == 0.0));
        assert!(!ui.tick(Duration::from_millis(40)));
    }

    fn some_outputs() -> OutputList {
        use dsdamp_control::OutputEntry;
        let entry = |id: &str, name: &str| OutputEntry::new(id.parse().unwrap(), name, "");
        let known = vec![entry("system", "System default output"), entry("sonos:R1", "Kitchen")];
        let more = (0..20).map(|i| entry(&format!("cast:TV {i}"), &format!("TV {i}"))).collect();
        OutputList::start(known, vec![(dsdamp_control::OutputKind::Cast, Box::new(|| Ok(more)))])
    }

    /// A window on the system output with only the main window open, and a menu that finds
    /// [`some_outputs`].
    fn ui_with_outputs() -> Ui {
        let mut state = State::default();
        state.output_id = "system".to_owned();
        let mut ui = Ui::new(Skin::default_skin(), state);
        ui.find_outputs = some_outputs;
        (ui.show_eq, ui.show_playlist) = (false, false);
        ui
    }

    /// Waits for the search of [`some_outputs`].
    fn found(ui: &mut Ui) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while ui.outputs.as_mut().unwrap().poll(&ui.state) {
            assert!(std::time::Instant::now() < deadline, "still searching");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn switch(id: &str) -> Action {
        Action::Send(Command::SwitchOutput(id.to_owned()))
    }

    #[test]
    fn the_output_menu_opens_by_mouse_and_picks_an_output() {
        // The options button in the title bar, and the clutterbar's O.
        for (x, y) in [(10, 7), (12, 28)] {
            let mut ui = ui_with_outputs();
            assert_eq!(click(&mut ui, x, y), vec![Action::Resize]);
            assert_eq!(ui.size(), (275, output_menu::MIN_HEIGHT));
            // Rows start at y 17 and are 18 high.
            assert!(ui.hover(60, 17 + 18 + 5));
            assert_eq!(click(&mut ui, 60, 17 + 18 + 5), vec![switch("sonos:R1"), Action::Resize]);
            assert_eq!(ui.size(), (275, 116));
        }
        // Press on the button, drag to the row, release.
        let mut ui = ui_with_outputs();
        assert_eq!(ui.press(10, 7), vec![Action::Resize]);
        assert!(ui.drag(60, 17 + 5).is_empty());
        assert_eq!(ui.release(60, 17 + 5), vec![switch("system"), Action::Resize]);
        // A press outside only closes it.
        click(&mut ui, 10, 7);
        assert_eq!(click(&mut ui, 270, 95), vec![Action::Resize]);
        assert!(ui.outputs.is_none());
    }

    #[test]
    fn the_output_menu_works_from_the_keyboard_and_scrolls() {
        let mut ui = ui_with_outputs();
        ui.main_shade = true;
        assert_eq!(ui.key(Key::Outputs), vec![Action::Resize]);
        assert!(ui.key(Key::Enter).is_empty(), "nothing is highlighted yet");
        found(&mut ui);
        // From the output in use down past the last visible row; the volume stays.
        for _ in 0..30 {
            assert!(ui.key(Key::VolumeDown).is_empty());
        }
        let mut frame = Frame::new(1, 1);
        frame.set_scale(2);
        ui.render(&mut frame);
        assert_eq!(frame.layout_size(), (275, output_menu::MIN_HEIGHT));
        ui.key(Key::VolumeUp);
        assert_eq!(ui.key(Key::Enter), vec![switch("cast:TV 18"), Action::Resize]);
        // The wheel scrolls the menu: the first row is now the third entry.
        ui.key(Key::Outputs);
        found(&mut ui);
        ui.wheel(2);
        assert_eq!(click(&mut ui, 60, 17 + 5), vec![switch("cast:TV 0"), Action::Resize]);
        ui.key(Key::Outputs);
        assert_eq!(ui.key(Key::Escape), vec![Action::Resize]);
        assert!(ui.outputs.is_none());
    }

    #[test]
    fn the_output_menu_marks_the_output_in_use_and_failures_are_shown() {
        dsdamp_skin::font::install_system();
        let mut ui = ui_with_outputs();
        ui.key(Key::Outputs);
        found(&mut ui);
        let draw = |ui: &Ui| {
            let mut frame = Frame::new(1, 1);
            ui.render(&mut frame);
            if let Ok(dir) = std::env::var("DSDAMP_SNAPSHOTS") {
                frame.to_image().save(format!("{dir}/outputs.png")).unwrap();
            }
            // The check mark's column in the first two rows.
            let dark = |row: i32| (0..18).any(|y| frame.get(LEFT_MARK, 17 + 18 * row + y) == 0xFF00_0000);
            (dark(0), dark(1))
        };
        assert_eq!(draw(&ui), (true, false));
        let mut state = State::default();
        (state.output_id, state.renderer) = ("sonos:R1".to_owned(), "Sonos Kitchen".to_owned());
        ui.event(Event::State(state));
        assert_eq!(draw(&ui), (false, true));
        assert_eq!(ui.message.as_ref().unwrap().0, "OUTPUT: Sonos Kitchen");
        ui.event(Event::OutputSwitchFailed { output: "cast:TV".to_owned(), error: "no answer".to_owned() });
        assert_eq!(ui.message.as_ref().unwrap().0, "CAN'T CHANGE OUTPUT: no answer");
    }

    /// The middle of a menu row's check mark.
    const LEFT_MARK: i32 = 19 + 11;

    #[test]
    fn clock_formats() {
        assert_eq!(clock(Duration::from_secs(83)), "1:23");
        assert_eq!(clock(Duration::from_secs(5000)), "1:23:20");
    }

    #[test]
    fn playlist_uses_queue_meta_for_sacd_tracks() {
        let mut ui = ui();
        let path: std::path::PathBuf = "/music/disc.iso#sacd:stereo:1".into();
        let mut state = State::default();
        state.queue = vec![path.clone()];
        state.queue_meta.insert(
            path,
            dsdamp_control::QueueMeta::new("Opening", Some("Soloist".to_owned()), Duration::from_secs(125)),
        );
        ui.event(Event::State(state));
        let view = ui.playlist_view();
        assert_eq!(view.tracks.len(), 1);
        assert_eq!(view.tracks[0].title, "Soloist - Opening");
        assert_eq!(view.tracks[0].length, "2:05");
    }
}
