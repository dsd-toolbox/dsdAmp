//! The OS window of an open [`Popup`](crate::popup::Popup): placed beside the main one, sized
//! and drawn like it.

use std::rc::Rc;

use dsdamp_skin::Frame;
use winit::dpi::PhysicalPosition;
use winit::event::{ElementState, KeyEvent, MouseButton, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{Key as WKey, ModifiersState, NamedKey};
use winit::window::{Window, WindowId};

use crate::popup::Key;
use crate::ui::{Action, Ui};
use crate::window::{Surface, WindowMetrics, present, wheel_rows};

/// An open popup's window.
pub struct PopupWindow {
    window: Rc<Window>,
    surface: Surface,
    frame: Frame,
    title: &'static str,
    metrics: WindowMetrics,
    /// The pointer, in layout pixels.
    cursor: (i32, i32),
    focused: bool,
}

impl PopupWindow {
    /// Opens a window for `ui`'s popup, or `None` when no popup is open.
    ///
    /// # Errors
    ///
    /// When the window system can't open or draw another window.
    pub fn open(
        event_loop: &ActiveEventLoop,
        main: Option<&Window>,
        ui: &Ui,
        zoom: f64,
    ) -> Result<Option<PopupWindow>, Box<dyn std::error::Error>> {
        let Some((title, size)) = ui.popup() else { return Ok(None) };
        let metrics = WindowMetrics::compute(size, zoom, main.map_or(1.0, Window::scale_factor));
        let mut attrs = Window::default_attributes()
            .with_title(title)
            .with_decorations(false)
            .with_resizable(false)
            .with_inner_size(metrics.physical_size);
        // Wayland places windows itself and does not say where the main one is.
        if let Some(at) = main.and_then(|w| w.outer_position().ok()) {
            let step = i32::try_from(metrics.scale * 24).unwrap_or(0);
            attrs = attrs.with_position(PhysicalPosition::new(at.x + step, at.y + step));
        }
        let window = Rc::new(event_loop.create_window(attrs)?);
        let context = softbuffer::Context::new(window.clone())?;
        let surface = Surface::new(&context, window.clone())?;
        window.focus_window();
        window.request_redraw();
        let (frame, cursor) = (Frame::new(1, 1), (-1, -1));
        let mut popup = PopupWindow { window, surface, frame, title, metrics, cursor, focused: true };
        popup.fit(size, zoom);
        Ok(Some(popup))
    }

    /// The window's id.
    pub fn id(&self) -> WindowId {
        self.window.id()
    }

    /// Whether this is the window for a popup titled `title`.
    pub fn shows(&self, title: &str) -> bool {
        self.title == title
    }

    /// Brings the window to the front.
    pub fn focus(&self) {
        self.window.focus_window();
    }

    /// Makes the window `size` layout pixels large, and draws it again.
    pub fn fit(&mut self, size: (u32, u32), zoom: f64) {
        let metrics = WindowMetrics::compute(size, zoom, self.window.scale_factor());
        if metrics != self.metrics {
            self.metrics = metrics;
            let _ = self.window.request_inner_size(metrics.physical_size);
        }
        self.window.request_redraw();
    }

    /// Handles a window event with `ui`'s popup.
    pub fn event(&mut self, event: WindowEvent, ui: &mut Ui, modifiers: ModifiersState) -> Vec<Action> {
        let (x, y) = self.cursor;
        match event {
            WindowEvent::CloseRequested => ui.close_popup(),
            WindowEvent::RedrawRequested => {
                self.frame.set_scale(self.metrics.scale);
                ui.render_popup(&mut self.frame, self.focused);
                if let Err(e) = present(&mut self.surface, &self.frame) {
                    ui.close_popup();
                    ui.say(format!("CAN'T DRAW: {e}"));
                }
                return Vec::new();
            }
            WindowEvent::Focused(focused) => self.focused = focused,
            WindowEvent::CursorMoved { position, .. } => {
                let k = f64::from(self.metrics.scale);
                self.cursor = ((position.x / k).floor() as i32, (position.y / k).floor() as i32);
                return Vec::new();
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                let actions = match state {
                    ElementState::Pressed => ui.press_popup(x, y),
                    ElementState::Released => ui.release_popup(x, y),
                };
                self.window.request_redraw();
                return actions;
            }
            WindowEvent::MouseWheel { delta, .. } => ui.wheel_popup(wheel_rows(delta)),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                let actions = match key(&event) {
                    Some(key) => ui.key_popup(key),
                    None => {
                        if let Some(text) = typed(&event, modifiers) {
                            ui.type_popup(text);
                        }
                        Vec::new()
                    }
                };
                self.window.request_redraw();
                return actions;
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {}
            _ => return Vec::new(),
        }
        self.window.request_redraw();
        Vec::new()
    }

    /// Lets the pointer move the window.
    pub fn drag(&self) {
        // Some window systems can't do this; the window just stays put.
        let _ = self.window.drag_window();
    }
}

/// The text a key types. Shortcuts type nothing; AltGr, which Windows reports as Ctrl and Alt,
/// does.
fn typed(event: &KeyEvent, modifiers: ModifiersState) -> Option<&str> {
    let shortcut = modifiers.control_key() != modifiers.alt_key() || modifiers.super_key();
    event.text.as_deref().filter(|_| !shortcut)
}

fn key(event: &KeyEvent) -> Option<Key> {
    let WKey::Named(named) = &event.logical_key else { return None };
    Some(match named {
        NamedKey::Escape => Key::Escape,
        NamedKey::Enter => Key::Enter,
        NamedKey::ArrowUp => Key::Up,
        NamedKey::ArrowDown => Key::Down,
        NamedKey::PageUp => Key::PageUp,
        NamedKey::PageDown => Key::PageDown,
        NamedKey::ArrowLeft => Key::Left,
        NamedKey::ArrowRight => Key::Right,
        NamedKey::Home => Key::Home,
        NamedKey::End => Key::End,
        NamedKey::Backspace => Key::Backspace,
        NamedKey::Delete => Key::Delete,
        _ => return None,
    })
}
