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
use winit::dpi::PhysicalSize;
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key as WKey, ModifiersState, NamedKey};
use winit::window::{Window, WindowId};

use crate::ui::{Action, Key, Ui};

/// Redraws per second while something moves (the time, the marquee).
const FRAME: Duration = Duration::from_millis(40);

type Surface = softbuffer::Surface<Rc<Window>, Rc<Window>>;

struct App {
    session: Session,
    ui: Ui,
    /// Layout pixels per logical pixel (Winamp's "double size").
    zoom: f64,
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
}

impl App {
    /// Physical pixels per layout pixel.
    fn scale(&self) -> u32 {
        let sf = self.window.as_ref().map_or(1.0, |w| w.scale_factor());
        (sf * self.zoom).round().clamp(1.0, 8.0) as u32
    }

    fn physical_size(&self) -> PhysicalSize<u32> {
        let (w, h) = self.ui.size();
        let k = self.scale();
        PhysicalSize::new(w * k, h * k)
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
                Action::Close => event_loop.exit(),
                Action::Resize => {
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

impl ApplicationHandler<Event> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_title("dsdamp")
            .with_decorations(false)
            .with_resizable(false)
            .with_inner_size(self.physical_size());
        let window = match event_loop.create_window(attrs) {
            Ok(w) => Rc::new(w),
            Err(e) => {
                self.error = Some(format!("can't open a window: {e}"));
                event_loop.exit();
                return;
            }
        };
        // Now that the display's scale is known, fit the window to it.
        let _ = window.request_inner_size(self.physical_size());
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

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: Event) {
        self.ui.event(event);
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::ScaleFactorChanged { .. } => {
                if let Some(w) = &self.window {
                    let _ = w.request_inner_size(self.physical_size());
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

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        // A drop of several files arrives as one event per file, then this.
        if !self.dropped.is_empty() {
            let files = std::mem::take(&mut self.dropped);
            let actions = self.ui.drop_files(files, self.cursor.0, self.cursor.1);
            self.act(actions, event_loop);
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
            event_loop.set_control_flow(ControlFlow::Wait);
        }
    }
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
        WKey::Character(_) if event.repeat => return None,
        WKey::Character(c) => match (c.to_lowercase().as_str(), modifiers.control_key()) {
            ("a", true) => Key::SelectAll,
            (_, true) => return None,
            ("z", _) => Key::Previous,
            ("x", _) => Key::Play,
            ("c", _) => Key::Pause,
            ("v", _) => Key::Stop,
            ("b", _) => Key::Next,
            ("m", _) => Key::Mute,
            _ => return None,
        },
        _ => return None,
    })
}

fn forward(events: Receiver<Event>, proxy: EventLoopProxy<Event>) {
    std::thread::spawn(move || {
        for e in events {
            if proxy.send_event(e).is_err() {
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
    zoom: f64,
) -> Result<(), Box<dyn std::error::Error>> {
    let event_loop = EventLoop::<Event>::with_user_event().build()?;
    forward(events, event_loop.create_proxy());
    let mut app = App {
        session,
        ui,
        zoom,
        window: None,
        surface: None,
        frame: Frame::new(1, 1),
        cursor: (0, 0),
        button_down: false,
        modifiers: ModifiersState::empty(),
        dropped: Vec::new(),
        last_tick: Instant::now(),
        error: None,
    };
    event_loop.run_app(&mut app)?;
    match app.error {
        Some(e) => Err(e.into()),
        None => Ok(()),
    }
}
