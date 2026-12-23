//! The OS window: winit for events, softbuffer for the pixels. It turns pointer input into
//! [`Ui`] calls and their [`Action`]s into commands for the core or window chrome. Nothing here
//! waits on the core: commands go out on a channel and the core's events come back as winit
//! user events, so the window never blocks playback and playback never blocks the window.

use std::num::NonZeroU32;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use dsdamp_control::file_info::FileInfo;
use dsdamp_control::{Event, Session};
use dsdamp_media as media;
use dsdamp_skin::Frame;
use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key as WKey, ModifiersState, NamedKey};
use winit::window::{Window, WindowId};

use crate::chrome::{self, Keeper};
use crate::picker::{self, Outcome};
use crate::popup_window::PopupWindow;
use crate::ui::{Action, Key, Ui};

/// Redraws per second while something moves (the time, the marquee).
const FRAME: Duration = Duration::from_millis(40);

pub type Surface = softbuffer::Surface<Rc<Window>, Rc<Window>>;

/// What wakes the event loop from another thread.
#[derive(Debug)]
#[expect(clippy::large_enum_variant, reason = "nearly every event is the large one, the core's")]
enum UserEvent {
    /// The core's news.
    Core(Event),
    /// The file dialog closed.
    Picked(Outcome),
    /// The media keys or the desktop's player panel.
    Media(media::Action),
    /// What a file for File Info holds, or why it can't be read.
    Info(PathBuf, Result<FileInfo, String>),
}

/// Integer render scale and matching physical window size, derived from one factor
/// (`zoom * scale_factor`) so the OS window and the rendered frame never disagree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowMetrics {
    /// Physical pixels per layout pixel.
    pub scale: u32,
    /// Window inner size in physical pixels.
    pub physical_size: PhysicalSize<u32>,
}

impl WindowMetrics {
    /// For a window of `layout_size`, at the user's `zoom` on a display's `scale_factor`.
    pub fn compute(layout_size: (u32, u32), zoom: f64, scale_factor: f64) -> Self {
        let sf = if scale_factor.is_finite() && scale_factor > 0.0 { scale_factor } else { 1.0 };
        let z = if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 };
        let scale = (sf * z).round().clamp(1.0, 8.0) as u32;
        Self {
            scale,
            physical_size: PhysicalSize::new(
                layout_size.0.saturating_mul(scale),
                layout_size.1.saturating_mul(scale),
            ),
        }
    }
}

struct App {
    session: Session,
    ui: Ui,
    /// Layout pixels per logical pixel (Winamp's "double size").
    zoom: f64,
    /// Remembers the layout and the place for the next run.
    chrome: Keeper,
    /// Display scale factor reported by the window system (1.0 until known).
    scale_factor: f64,
    /// Where a file dialog's thread sends its outcome.
    proxy: EventLoopProxy<UserEvent>,
    window: Option<Rc<Window>>,
    surface: Option<Surface>,
    /// Jump to File or File Info.
    popup: Option<PopupWindow>,
    /// The main window's title now.
    title: String,
    frame: Frame,
    /// The pointer, in layout pixels.
    cursor: (i32, i32),
    button_down: bool,
    modifiers: ModifiersState,
    dropped: Vec<PathBuf>,
    last_tick: Instant,
    error: Option<String>,
    #[cfg(test)]
    test_drop: Option<std::sync::mpsc::Sender<Vec<PathBuf>>>,
    #[cfg(test)]
    test_deadline: Option<Instant>,
}

impl App {
    fn metrics(&self) -> WindowMetrics {
        WindowMetrics::compute(self.ui.size(), self.zoom, self.scale_factor)
    }

    /// Physical pixels per layout pixel.
    fn scale(&self) -> u32 {
        self.metrics().scale
    }

    fn physical_size(&self) -> PhysicalSize<u32> {
        self.metrics().physical_size
    }

    /// Updates the display scale factor and returns the matching physical window size.
    fn apply_scale_factor(&mut self, scale_factor: f64) -> PhysicalSize<u32> {
        self.scale_factor = scale_factor;
        self.physical_size()
    }

    fn act(&mut self, actions: Vec<Action>, event_loop: &ActiveEventLoop) {
        for a in actions {
            match a {
                Action::Send(c) => {
                    if let Err(e) = self.session.send(c) {
                        self.ui.say(format!("CORE: {e}"));
                    }
                }
                Action::DragWindow => {
                    if let Some(w) = &self.window {
                        // Some window systems can't do this; the window just stays put.
                        let _ = w.drag_window();
                    }
                    self.button_down = false;
                }
                Action::Minimize => {
                    if let Some(w) = &self.window {
                        w.set_minimized(true);
                    }
                }
                Action::Pick(kind) => {
                    let proxy = self.proxy.clone();
                    let done = move |outcome| {
                        // The window closed first: nobody is left to tell.
                        let _ = proxy.send_event(UserEvent::Picked(outcome));
                    };
                    if let Err(e) = picker::open(kind, self.window.as_deref(), done) {
                        self.ui.picked(Outcome::Failed(e.to_string()));
                    }
                }
                Action::ReadInfo(path) => self.read_info(path),
                // A popup that isn't open yet comes to the front when it opens.
                Action::ShowPopup => {
                    if let Some(popup) = &self.popup {
                        popup.focus();
                    }
                }
                Action::DragPopup => {
                    if let Some(popup) = &self.popup {
                        popup.drag();
                    }
                }
                Action::Close => event_loop.exit(),
                Action::Resize => {
                    let layout = self.ui.layout();
                    self.chrome.change(|c| c.layout = layout);
                    if let Some(w) = &self.window {
                        let _ = w.request_inner_size(self.physical_size());
                    }
                }
            }
        }
        self.after_change(event_loop);
    }

    /// Brings the OS windows in line with the [`Ui`]: the title, the popup and what is drawn.
    fn after_change(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(w) = &self.window {
            let title = self.ui.window_title();
            if title != self.title {
                w.set_title(&title);
                self.title = title;
            }
            w.request_redraw();
        }
        match (self.ui.popup(), &mut self.popup) {
            (None, popup) => *popup = None,
            (Some((title, size)), Some(popup)) if popup.shows(title) => popup.fit(size, self.zoom),
            (Some(_), _) => {
                self.popup = None;
                match PopupWindow::open(event_loop, self.window.as_deref(), &self.ui, self.zoom) {
                    Ok(popup) => self.popup = popup,
                    Err(e) => {
                        self.ui.close_popup();
                        self.ui.say(format!("CAN'T OPEN A WINDOW: {e}"));
                    }
                }
            }
        }
    }

    /// Reads a file for File Info on a thread of its own: it may be on a slow disk.
    fn read_info(&mut self, path: PathBuf) {
        let proxy = self.proxy.clone();
        let wanted = path.clone();
        let read = move || {
            let info = FileInfo::read(&wanted).map_err(|e| e.to_string());
            // The window closed first: nobody is left to tell.
            let _ = proxy.send_event(UserEvent::Info(wanted, info));
        };
        if let Err(e) = std::thread::Builder::new().name("dsdamp-info".to_owned()).spawn(read) {
            self.ui.info_read(&path, Err(e.to_string()));
        }
    }

    /// Carries out what the media keys or the desktop's player panel ask for.
    fn media(&mut self, action: media::Action, event_loop: &ActiveEventLoop) {
        match action {
            media::Action::Send(command) => self.act(vec![Action::Send(command)], event_loop),
            media::Action::Raise => {
                if let Some(w) = &self.window {
                    w.set_minimized(false);
                    w.focus_window();
                }
            }
            media::Action::Quit => event_loop.exit(),
            _ => {}
        }
    }

    /// Notes where the window stands, for the next run. Wayland does not say; a minimised
    /// window is nowhere.
    fn remember_place(&mut self) {
        let at = self.window.as_ref().filter(|w| w.is_minimized() != Some(true));
        if let Some(at) = at.and_then(|w| w.outer_position().ok()) {
            self.chrome.change(|c| c.position = Some((at.x, at.y)));
        }
    }

    fn redraw(&mut self) {
        let k = self.scale();
        self.frame.set_scale(k);
        self.ui.render(&mut self.frame);
        let Some(surface) = self.surface.as_mut() else { return };
        if let Err(e) = present(surface, &self.frame) {
            self.error = Some(e.to_string());
        }
    }
}

/// Shows `frame` in the window of `surface`.
///
/// # Errors
///
/// When the window system takes no picture.
pub fn present(surface: &mut Surface, frame: &Frame) -> Result<(), softbuffer::SoftBufferError> {
    let (Some(w), Some(h)) = (NonZeroU32::new(frame.width), NonZeroU32::new(frame.height)) else {
        return Ok(());
    };
    surface.resize(w, h)?;
    let mut buffer = surface.buffer_mut()?;
    // The window may still be at its old size for a moment: copy what fits.
    for (dst, src) in buffer.iter_mut().zip(&frame.pixels) {
        *dst = src & 0x00FF_FFFF;
    }
    buffer.present()
}

/// How many rows a turn of the wheel scrolls.
pub fn wheel_rows(delta: MouseScrollDelta) -> i32 {
    match delta {
        MouseScrollDelta::LineDelta(_, y) => -(y * 3.0).round() as i32,
        MouseScrollDelta::PixelDelta(p) => -(p.y / 13.0).round() as i32,
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let initial_sf = event_loop.primary_monitor().map_or(1.0, |m| m.scale_factor());
        let initial_size = self.apply_scale_factor(initial_sf);
        let mut attrs = Window::default_attributes()
            .with_title("dsdamp")
            .with_decorations(false)
            .with_resizable(false)
            .with_inner_size(initial_size);
        let screens = event_loop.available_monitors().map(|m| {
            let (at, size) = (m.position(), m.size());
            (at.x, at.y, size.width, size.height)
        });
        if let Some(at) = self.chrome.get().position.filter(|at| chrome::reachable(*at, screens)) {
            attrs = attrs.with_position(PhysicalPosition::new(at.0, at.1));
        }
        let window = match event_loop.create_window(attrs) {
            Ok(w) => Rc::new(w),
            Err(e) => {
                self.error = Some(format!("can't open a window: {e}"));
                event_loop.exit();
                return;
            }
        };
        // Now that the display's scale is known, update it before storing the window so
        // the inner size and render scale stay derived from the same factor.
        let actual_size = self.apply_scale_factor(window.scale_factor());
        if actual_size != initial_size {
            let _ = window.request_inner_size(actual_size);
        }
        let surface = softbuffer::Context::new(window.clone()).and_then(|c| Surface::new(&c, window.clone()));
        match surface {
            Ok(s) => self.surface = Some(s),
            Err(e) => {
                self.error = Some(format!("can't draw in the window: {e}"));
                event_loop.exit();
                return;
            }
        }
        window.request_redraw();
        self.window = Some(window);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Core(event) => self.ui.event(event),
            UserEvent::Picked(outcome) => {
                if let Outcome::Failed(why) = &outcome {
                    eprintln!("dsdamp: can't open a file dialog: {why}");
                }
                let actions = self.ui.picked(outcome);
                self.act(actions, event_loop);
            }
            UserEvent::Media(action) => self.media(action, event_loop),
            UserEvent::Info(path, info) => self.ui.info_read(&path, info),
        }
        self.after_change(event_loop);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if self.window.as_ref().is_none_or(|w| w.id() != id) {
            if let WindowEvent::ModifiersChanged(m) = &event {
                self.modifiers = m.state();
            }
            // Events of a popup that has just closed still come in.
            if let Some(popup) = self.popup.as_mut().filter(|p| p.id() == id) {
                let redraw = event == WindowEvent::RedrawRequested;
                let actions = popup.event(event, &mut self.ui, self.modifiers);
                if !redraw || self.ui.popup().is_none() {
                    self.act(actions, event_loop);
                }
            }
            return;
        }
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::Resized(_) => {
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
            WindowEvent::Moved(_) => self.remember_place(),
            WindowEvent::ScaleFactorChanged { scale_factor, mut inner_size_writer } => {
                let target = self.apply_scale_factor(scale_factor);
                let _ = inner_size_writer.request_inner_size(target);
                if let Some(w) = &self.window {
                    // On X11, inner_size_writer does not update WM_NORMAL_HINTS for
                    // non-resizable windows; requesting the size on the window does.
                    // Gate to X11 to avoid a double configure race on Wayland.
                    if is_x11(w) {
                        let _ = w.request_inner_size(target);
                    }
                    w.request_redraw();
                }
            }
            WindowEvent::Focused(f) => {
                self.ui.focus(f);
                self.act(Vec::new(), event_loop);
            }
            WindowEvent::CursorMoved { position, .. } => {
                let k = f64::from(self.scale());
                self.cursor = ((position.x / k).floor() as i32, (position.y / k).floor() as i32);
                if self.button_down {
                    let actions = self.ui.drag(self.cursor.0, self.cursor.1);
                    self.act(actions, event_loop);
                } else if self.ui.hover(self.cursor.0, self.cursor.1) {
                    self.act(Vec::new(), event_loop);
                }
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                let (x, y) = self.cursor;
                let actions = match state {
                    ElementState::Pressed => {
                        self.button_down = true;
                        self.ui.press(x, y)
                    }
                    ElementState::Released => {
                        self.button_down = false;
                        self.ui.release(x, y)
                    }
                };
                self.act(actions, event_loop);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                self.ui.wheel(wheel_rows(delta));
                self.act(Vec::new(), event_loop);
            }
            WindowEvent::DroppedFile(path) => self.dropped.push(path),
            WindowEvent::ModifiersChanged(m) => {
                self.modifiers = m.state();
                self.ui.modifiers(self.modifiers.control_key(), self.modifiers.shift_key());
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if let Some(key) = key(&event, self.modifiers) {
                    let actions = self.ui.key(key);
                    self.act(actions, event_loop);
                }
            }
            _ => {}
        }
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        // Not every window system reports every move.
        self.remember_place();
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        // A drop of several files arrives as one event per file, then this.
        if !self.dropped.is_empty() {
            let files = std::mem::take(&mut self.dropped);
            #[cfg(test)]
            let seen = files.clone();
            let actions = self.ui.drop_files(files, self.cursor.0, self.cursor.1);
            self.act(actions, event_loop);
            #[cfg(test)]
            if let Some(tx) = &self.test_drop {
                let _ = tx.send(seen);
                event_loop.exit();
                return;
            }
        }
        #[cfg(test)]
        if self.test_deadline.is_some_and(|d| Instant::now() >= d) {
            self.error = Some("timed out waiting for dropped files".to_owned());
            event_loop.exit();
            return;
        }
        if self.ui.wants_visualiser() {
            let v = self.session.visualiser();
            self.ui.visualiser(&v.levels, &v.samples, v.channels);
        }
        let now = Instant::now();
        let moved = self.ui.tick(now - self.last_tick);
        self.last_tick = now;
        if moved {
            if let Some(w) = &self.window {
                w.request_redraw();
            }
            event_loop.set_control_flow(ControlFlow::WaitUntil(now + FRAME));
        } else {
            #[cfg(test)]
            if let Some(deadline) = self.test_deadline {
                event_loop.set_control_flow(ControlFlow::WaitUntil(deadline));
                return;
            }
            event_loop.set_control_flow(ControlFlow::Wait);
        }
    }
}

/// Whether `window` is backed by X11 (Xlib or XCB).
fn is_x11(window: &Window) -> bool {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    matches!(
        window.window_handle().ok().map(|h| h.as_raw()),
        Some(RawWindowHandle::Xlib(_) | RawWindowHandle::Xcb(_))
    )
}

/// Winamp's keys, from a key press.
fn key(event: &KeyEvent, modifiers: ModifiersState) -> Option<Key> {
    if event.state != ElementState::Pressed {
        return None;
    }
    Some(match &event.logical_key {
        WKey::Named(NamedKey::ArrowUp) => Key::VolumeUp,
        WKey::Named(NamedKey::ArrowDown) => Key::VolumeDown,
        WKey::Named(NamedKey::ArrowLeft) => Key::Back,
        WKey::Named(NamedKey::ArrowRight) => Key::Forward,
        WKey::Named(NamedKey::Delete) => Key::Delete,
        WKey::Named(NamedKey::Enter) => Key::Enter,
        WKey::Named(NamedKey::Escape) => Key::Escape,
        WKey::Named(NamedKey::F3) => Key::Info,
        WKey::Character(_) if event.repeat => return None,
        WKey::Character(c) => match (c.to_lowercase().as_str(), modifiers.control_key()) {
            ("a", true) => Key::SelectAll,
            ("o", true) => Key::OpenPlaylist,
            ("f", true) => Key::Jump,
            (_, true) => return None,
            ("3", _) if modifiers.alt_key() => Key::Info,
            ("j", _) => Key::Jump,
            ("z", _) => Key::Previous,
            ("x", _) => Key::Play,
            ("c", _) => Key::Pause,
            ("v", _) => Key::Stop,
            ("b", _) => Key::Next,
            ("m", _) => Key::Mute,
            ("u", _) => Key::Outputs,
            ("l", _) if modifiers.shift_key() => Key::OpenFolder,
            ("l", _) => Key::OpenFiles,
            _ => return None,
        },
        _ => return None,
    })
}

/// Forwards the core's events to the window's event loop, on a thread of its own.
fn forward(events: Receiver<Event>, proxy: EventLoopProxy<UserEvent>) {
    std::thread::spawn(move || {
        for e in events {
            if proxy.send_event(UserEvent::Core(e)).is_err() {
                break;
            }
        }
    });
}

/// Media keys and "now playing" on the desktop, until dropped. The window does without them
/// where they can't start.
fn media_controls(session: &Session, proxy: EventLoopProxy<UserEvent>) -> Option<media::Controls> {
    let player = media::Player {
        name: "dsdamp",
        identity: "dsdamp",
        desktop_entry: Some("org.dsdtoolbox.DsdAmp"),
        can_raise: true,
    };
    let events = session.subscribe();
    let act = move |action| {
        let _ = proxy.send_event(UserEvent::Media(action));
    };
    media::Controls::start(player, session.state(), events, act).ok()
}

/// Opens the window and runs until it closes, drawing `events` from the core.
///
/// # Errors
///
/// When the window system can't be reached or the window can't be drawn.
pub fn run(
    session: Session,
    events: Receiver<Event>,
    ui: Ui,
    chrome: Keeper,
) -> Result<(), Box<dyn std::error::Error>> {
    let event_loop = EventLoop::<UserEvent>::with_user_event().build()?;
    forward(events, event_loop.create_proxy());
    let _media = media_controls(&session, event_loop.create_proxy());
    let mut app = App {
        session,
        ui,
        zoom: chrome.get().zoom,
        chrome,
        scale_factor: 1.0,
        proxy: event_loop.create_proxy(),
        window: None,
        surface: None,
        popup: None,
        title: String::new(),
        frame: Frame::new(1, 1),
        cursor: (0, 0),
        button_down: false,
        modifiers: ModifiersState::empty(),
        dropped: Vec::new(),
        last_tick: Instant::now(),
        error: None,
        #[cfg(test)]
        test_drop: None,
        #[cfg(test)]
        test_deadline: None,
    };
    event_loop.run_app(&mut app)?;
    match app.error {
        Some(e) => Err(e.into()),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLASSIC_STACK: (u32, u32) = (275, 116 + 116 + 232);

    #[test]
    fn metrics_match_at_standard_and_fractional_scales() {
        // (zoom, scale_factor, expected_scale)
        let cases = [
            (1.0, 1.0, 1),
            (1.0, 1.25, 1),
            (1.0, 1.5, 2),
            (1.0, 2.0, 2),
            (2.0, 1.0, 2),
            (2.0, 1.25, 3),
            (2.0, 1.5, 3),
            (2.0, 2.0, 4),
        ];
        for (zoom, sf, expected_scale) in cases {
            let m = WindowMetrics::compute(CLASSIC_STACK, zoom, sf);
            assert_eq!(m.scale, expected_scale, "zoom={zoom} sf={sf}");
            assert_eq!(
                m.physical_size,
                PhysicalSize::new(CLASSIC_STACK.0 * expected_scale, CLASSIC_STACK.1 * expected_scale),
                "inner size must derive from the same scale as rendering (zoom={zoom} sf={sf})"
            );
        }
    }

    #[test]
    fn metrics_clamp_and_reject_invalid_factors() {
        let clamped = WindowMetrics::compute(CLASSIC_STACK, 4.0, 4.0);
        assert_eq!(clamped.scale, 8);
        assert_eq!(clamped.physical_size, PhysicalSize::new(CLASSIC_STACK.0 * 8, CLASSIC_STACK.1 * 8));

        for bad in [0.0, -2.0, f64::NAN, f64::INFINITY] {
            let m = WindowMetrics::compute(CLASSIC_STACK, 2.0, bad);
            assert_eq!(m.scale, 2, "bad scale_factor={bad}");
            assert_eq!(m.physical_size, PhysicalSize::new(CLASSIC_STACK.0 * 2, CLASSIC_STACK.1 * 2));
        }

        let bad_zoom = WindowMetrics::compute(CLASSIC_STACK, f64::NAN, 1.5);
        assert_eq!(bad_zoom.scale, 2);
        assert_eq!(bad_zoom.physical_size, PhysicalSize::new(CLASSIC_STACK.0 * 2, CLASSIC_STACK.1 * 2));
    }

    #[test]
    fn metrics_cover_window_combinations_and_scale_transitions() {
        let layouts = [
            (275, 116),          // main only
            (275, 116 + 116),    // main + eq
            (275, 116 + 232),    // main + playlist
            (275, 14 + 14 + 14), // all shaded
            CLASSIC_STACK,       // main + eq + playlist
        ];
        // Both X11 and Wayland pass scale_factor changes through the same calculation.
        for layout in layouts {
            for sf in [1.0, 1.25, 1.5, 2.0, 1.0] {
                let m = WindowMetrics::compute(layout, 2.0, sf);
                assert_eq!(m.physical_size.width, layout.0 * m.scale);
                assert_eq!(m.physical_size.height, layout.1 * m.scale);
            }
        }
    }

    /// Minimal 1-sample, 44.1 kHz, 16-bit mono PCM WAV so the core can probe the dropped file.
    #[cfg(target_os = "linux")]
    fn tiny_wav() -> Vec<u8> {
        let mut out = Vec::with_capacity(46);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&38u32.to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // PCM
        out.extend_from_slice(&1u16.to_le_bytes()); // mono
        out.extend_from_slice(&44_100u32.to_le_bytes());
        out.extend_from_slice(&88_200u32.to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&0i16.to_le_bytes());
        out
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires an X11 display (Xvfb); run in CI via xvfb-run"]
    fn x11_xdnd_drop_reaches_session_queue() -> Result<(), Box<dyn std::error::Error>> {
        use dsdamp_control::outputs;
        use dsdamp_skin::Skin;
        use winit::platform::x11::EventLoopBuilderExtX11;

        let nanos =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        let dir = std::env::temp_dir().join(format!("dsdamp-xdnd-test-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let dsf_path = dir.join("track.dsf");
        let flac_path = dir.join("track.flac");
        let wav_path = dir.join("track.wav");
        std::fs::write(&dsf_path, b"")?;
        std::fs::write(&flac_path, b"")?;
        std::fs::write(&wav_path, tiny_wav())?;
        let expected = vec![
            std::fs::canonicalize(&dsf_path)?,
            std::fs::canonicalize(&flac_path)?,
            std::fs::canonicalize(&wav_path)?,
        ];

        let session = Session::start(outputs::null())?;
        let events = session.subscribe();
        let ui = Ui::new(Skin::default_skin(), session.state());
        let event_loop = EventLoop::<UserEvent>::with_user_event().with_any_thread(true).build()?;
        forward(events, event_loop.create_proxy());

        let (drop_tx, drop_rx) = std::sync::mpsc::channel();
        let sender_paths = expected.clone();
        let sender = std::thread::spawn(move || {
            let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/x11_xdnd_drop.py");
            std::process::Command::new("python3").arg(script).args(sender_paths).status()
        });

        let mut app = App {
            session,
            ui,
            zoom: 1.0,
            chrome: Keeper::default(),
            scale_factor: 1.0,
            proxy: event_loop.create_proxy(),
            window: None,
            surface: None,
            popup: None,
            title: String::new(),
            frame: Frame::new(1, 1),
            cursor: (0, 0),
            button_down: false,
            modifiers: ModifiersState::empty(),
            dropped: Vec::new(),
            last_tick: Instant::now(),
            error: None,
            test_drop: Some(drop_tx),
            test_deadline: Some(Instant::now() + Duration::from_secs(15)),
        };
        let loop_res = event_loop.run_app(&mut app);
        let sender_status = sender.join().map_err(|_| "XDND sender thread panicked")??;

        let check = (|| -> Result<(), Box<dyn std::error::Error>> {
            loop_res?;
            if let Some(e) = app.error {
                return Err(e.into());
            }
            assert!(sender_status.success(), "XDND sender exited with {sender_status}");
            let got = drop_rx.try_recv()?;
            assert_eq!(got, expected);

            let wait_until = Instant::now() + Duration::from_secs(5);
            while Instant::now() < wait_until {
                if app.session.state().queue.contains(&expected[2]) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(
                app.session.state().queue.contains(&expected[2]),
                "dropped playable file did not enter session queue: {:?}",
                app.session.state().queue
            );
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&dir);
        check
    }
}
