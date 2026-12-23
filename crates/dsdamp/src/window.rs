//! The OS window: winit for events, softbuffer for the pixels. It turns pointer input into
//! [`Ui`] calls and their [`Action`]s into commands for the core or window chrome. Nothing here
//! waits on the core: commands go out on a channel and the core's events come back as winit
//! user events, so the window never blocks playback and playback never blocks the window.

use std::num::NonZeroU32;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use dsdamp_control::{Event, Session};
use dsdamp_skin::Frame;
use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key as WKey, ModifiersState, NamedKey};
use winit::window::{Window, WindowId};

use crate::chrome::{self, Keeper};
use crate::picker::{self, Outcome};
use crate::ui::{Action, Key, Ui};

/// Redraws per second while something moves (the time, the marquee).
const FRAME: Duration = Duration::from_millis(40);

type Surface = softbuffer::Surface<Rc<Window>, Rc<Window>>;

/// What wakes the event loop from another thread.
#[derive(Debug)]
#[expect(clippy::large_enum_variant, reason = "nearly every event is the large one, the core's")]
enum UserEvent {
    /// The core's news.
    Core(Event),
    /// The file dialog closed.
    Picked(Outcome),
}

/// Integer render scale and matching physical window size, derived from one factor
/// (`zoom * scale_factor`) so the OS window and the rendered frame never disagree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WindowMetrics {
    /// Physical pixels per layout pixel.
    scale: u32,
    /// Window inner size in physical pixels.
    physical_size: PhysicalSize<u32>,
}

impl WindowMetrics {
    fn compute(layout_size: (u32, u32), zoom: f64, scale_factor: f64) -> Self {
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
        if let Some(w) = &self.window {
            w.request_redraw();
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
        let (Some(w), Some(h)) = (NonZeroU32::new(self.frame.width), NonZeroU32::new(self.frame.height))
        else {
            return;
        };
        if let Err(e) = surface.resize(w, h) {
            self.error = Some(e.to_string());
            return;
        }
        let mut buffer = match surface.buffer_mut() {
            Ok(b) => b,
            Err(e) => {
                self.error = Some(e.to_string());
                return;
            }
        };
        // The window may still be at its old size for a moment: copy what fits.
        for (dst, src) in buffer.iter_mut().zip(&self.frame.pixels) {
            *dst = src & 0x00FF_FFFF;
        }
        if let Err(e) = buffer.present() {
            self.error = Some(e.to_string());
        }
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
        }
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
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
                let rows = match delta {
                    MouseScrollDelta::LineDelta(_, y) => -(y * 3.0).round() as i32,
                    MouseScrollDelta::PixelDelta(p) => -(p.y / 13.0).round() as i32,
                };
                self.ui.wheel(rows);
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

/// Forwards the core's events to the window's event loop, on a thread of its own.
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
        WKey::Character(_) if event.repeat => return None,
        WKey::Character(c) => match (c.to_lowercase().as_str(), modifiers.control_key()) {
            ("a", true) => Key::SelectAll,
            ("o", true) => Key::OpenPlaylist,
            (_, true) => return None,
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

fn forward(events: Receiver<Event>, proxy: EventLoopProxy<UserEvent>) {
    std::thread::spawn(move || {
        for e in events {
            if proxy.send_event(UserEvent::Core(e)).is_err() {
                break;
            }
        }
    });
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
    let mut app = App {
        session,
        ui,
        zoom: chrome.get().zoom,
        chrome,
        scale_factor: 1.0,
        proxy: event_loop.create_proxy(),
        window: None,
        surface: None,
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
