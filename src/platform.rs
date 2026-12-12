//! Native windows (winit + softbuffer) showing a logical pixel bitmap scaled up, and per-frame input
//! snapshots collected from the window events.

use crate::gfx::Bitmap;
use anyhow::{Result, anyhow};
use std::num::NonZeroU32;
use std::rc::Rc;
use web_time::Instant;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{Key as WinitKey, ModifiersState, NamedKey};
use winit::window::{Window, WindowId};

/// Mouse buttons in [`Input`] arrays.
pub const LEFT: usize = 0;
pub const RIGHT: usize = 1;
pub const MIDDLE: usize = 2;

/// Keys the engine reacts to. Letters, digits and punctuation follow the keyboard layout (the key
/// labelled `Z` is `Key::Z` on a German keyboard, too).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[rustfmt::skip]
pub enum Key {
    A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, T, U, V, W, X, Y, Z,
    Key0, Key1, Key2, Key3, Key4, Key5, Key6, Key7, Key8, Key9,
    F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12,
    Escape, Enter, Space, Tab, Backspace, Delete,
    Left, Right, Up, Down, Home, End, PageUp, PageDown,
    Period, Comma, Minus, Slash,
}

#[rustfmt::skip]
const LETTERS: [Key; 26] = [
    Key::A, Key::B, Key::C, Key::D, Key::E, Key::F, Key::G, Key::H, Key::I, Key::J, Key::K, Key::L, Key::M,
    Key::N, Key::O, Key::P, Key::Q, Key::R, Key::S, Key::T, Key::U, Key::V, Key::W, Key::X, Key::Y, Key::Z,
];
#[rustfmt::skip]
const DIGITS: [Key; 10] = [
    Key::Key0, Key::Key1, Key::Key2, Key::Key3, Key::Key4, Key::Key5, Key::Key6, Key::Key7, Key::Key8, Key::Key9,
];
#[rustfmt::skip]
const FUNCTION_KEYS: [(NamedKey, Key); 12] = [
    (NamedKey::F1, Key::F1), (NamedKey::F2, Key::F2), (NamedKey::F3, Key::F3), (NamedKey::F4, Key::F4),
    (NamedKey::F5, Key::F5), (NamedKey::F6, Key::F6), (NamedKey::F7, Key::F7), (NamedKey::F8, Key::F8),
    (NamedKey::F9, Key::F9), (NamedKey::F10, Key::F10), (NamedKey::F11, Key::F11), (NamedKey::F12, Key::F12),
];

fn map_key(key: &WinitKey) -> Option<Key> {
    match key {
        WinitKey::Named(n) => Some(match n {
            NamedKey::Escape => Key::Escape,
            NamedKey::Enter => Key::Enter,
            NamedKey::Space => Key::Space,
            NamedKey::Tab => Key::Tab,
            NamedKey::Backspace => Key::Backspace,
            NamedKey::Delete => Key::Delete,
            NamedKey::ArrowLeft => Key::Left,
            NamedKey::ArrowRight => Key::Right,
            NamedKey::ArrowUp => Key::Up,
            NamedKey::ArrowDown => Key::Down,
            NamedKey::Home => Key::Home,
            NamedKey::End => Key::End,
            NamedKey::PageUp => Key::PageUp,
            NamedKey::PageDown => Key::PageDown,
            _ => return FUNCTION_KEYS.iter().find(|(f, _)| f == n).map(|&(_, k)| k),
        }),
        WinitKey::Character(s) => {
            let mut chars = s.chars();
            let c = chars.next()?.to_ascii_lowercase();
            if chars.next().is_some() {
                return None;
            }
            Some(match c {
                'a'..='z' => LETTERS[c as usize - 'a' as usize],
                '0'..='9' => DIGITS[c as usize - '0' as usize],
                '.' => Key::Period,
                ',' => Key::Comma,
                '-' => Key::Minus,
                '/' => Key::Slash,
                _ => return None,
            })
        }
        _ => None,
    }
}

/// One frame of input, in logical pixel coordinates.
#[derive(Clone, Debug, Default)]
pub struct Input {
    /// Mouse position, `None` when outside the window or when the window has no focus.
    pub mouse: Option<(i32, i32)>,
    pub down: [bool; 3],
    pub pressed: [bool; 3],
    pub released: [bool; 3],
    pub double_click: bool,
    pub wheel: f32,
    /// Keys pressed this frame (including key repeat).
    pub keys: Vec<Key>,
    /// Typed text this frame.
    pub chars: Vec<char>,
    pub shift: bool,
    /// Ctrl, or Cmd on macOS.
    pub ctrl: bool,
    pub alt: bool,
    /// Whether this window has focus.
    pub focused: bool,
}

impl Input {
    pub fn key(&self, k: Key) -> bool {
        self.keys.contains(&k)
    }
    /// The number key 1–9 pressed this frame, counted from 0 (`1` is 0).
    pub fn digit(&self) -> Option<usize> {
        DIGITS[1..].iter().position(|k| self.key(*k))
    }
}

/// A window showing a logical `w × h` bitmap scaled up to fill it (nearest neighbour).
///
/// Only the focused window sees the mouse, and it hides the OS cursor (winit hides it only while
/// the mouse is over the window) so that the engine's pixel cursor is the only one.
pub struct PixelWindow {
    window: Rc<Window>,
    surface: softbuffer::Surface<Rc<Window>, Rc<Window>>,
    pub w: i32,
    pub h: i32,
    closed: bool,
    focused: bool,
    /// Mouse position in physical pixels, `None` outside the window.
    cursor: Option<(f64, f64)>,
    mods: ModifiersState,
    /// Events since the last [`poll`](Self::poll).
    frame: Input,
    last_click: Option<(Instant, (i32, i32))>,
    /// Source column for each output column of the last [`present`](Self::present).
    x_map: Vec<usize>,
    /// The bitmap shown last; an unchanged frame is not presented again (presenting a full-size
    /// buffer is the most expensive part of a frame).
    shown: Vec<u32>,
    /// The window contents must be presented again (exposed, resized, moved to another screen).
    dirty: bool,
}

impl PixelWindow {
    /// Opens a window of `w × h` logical pixels times `scale`.
    pub fn new(el: &ActiveEventLoop, title: &str, w: i32, h: i32, scale: usize) -> Result<Self> {
        let scale = scale.max(1) as u32;
        let attrs = Window::default_attributes()
            .with_title(title)
            .with_inner_size(LogicalSize::new(w as u32 * scale, h as u32 * scale))
            .with_resizable(false);
        // in the browser: a canvas appended to the page body
        #[cfg(target_arch = "wasm32")]
        let attrs = winit::platform::web::WindowAttributesExtWebSys::with_append(attrs, true);
        let window =
            Rc::new(el.create_window(attrs).map_err(|e| anyhow!("cannot open window '{title}': {e}"))?);
        let context = softbuffer::Context::new(window.clone()).map_err(|e| anyhow!("softbuffer: {e}"))?;
        let surface =
            softbuffer::Surface::new(&context, window.clone()).map_err(|e| anyhow!("softbuffer: {e}"))?;
        Ok(PixelWindow {
            window,
            surface,
            w,
            h,
            closed: false,
            focused: false,
            cursor: None,
            mods: ModifiersState::empty(),
            frame: Input::default(),
            last_click: None,
            x_map: Vec::new(),
            shown: Vec::new(),
            dirty: true,
        })
    }

    pub fn id(&self) -> WindowId {
        self.window.id()
    }

    pub fn is_open(&self) -> bool {
        !self.closed
    }

    /// Feeds one window event into the input collected for the next [`poll`](Self::poll).
    pub fn handle(&mut self, event: &WindowEvent) {
        let f = &mut self.frame;
        match event {
            WindowEvent::CloseRequested => self.closed = true,
            WindowEvent::RedrawRequested
            | WindowEvent::Resized(_)
            | WindowEvent::ScaleFactorChanged { .. } => self.dirty = true,
            WindowEvent::Focused(focused) => {
                self.focused = *focused;
                self.window.set_cursor_visible(!focused);
                if !focused {
                    f.released = f.down;
                    f.down = [false; 3];
                }
            }
            WindowEvent::CursorMoved { position, .. } => self.cursor = Some((position.x, position.y)),
            WindowEvent::CursorLeft { .. } => self.cursor = None,
            WindowEvent::MouseInput { state, button, .. } => {
                let i = match button {
                    MouseButton::Left => LEFT,
                    MouseButton::Right => RIGHT,
                    MouseButton::Middle => MIDDLE,
                    _ => return,
                };
                match state {
                    ElementState::Pressed if self.focused => {
                        f.down[i] = true;
                        f.pressed[i] = true;
                    }
                    ElementState::Released if f.down[i] => {
                        f.down[i] = false;
                        f.released[i] = true;
                    }
                    _ => {}
                }
            }
            WindowEvent::MouseWheel { delta, .. } if self.focused => {
                f.wheel += match delta {
                    MouseScrollDelta::LineDelta(_, y) => *y,
                    MouseScrollDelta::PixelDelta(p) => p.y as f32 / 16.0,
                };
            }
            WindowEvent::ModifiersChanged(m) => self.mods = m.state(),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                if let Some(k) = map_key(&event.logical_key) {
                    f.keys.push(k);
                }
                // no text from shortcuts like Cmd+S
                if !self.mods.control_key()
                    && !self.mods.super_key()
                    && let Some(text) = &event.text
                {
                    f.chars.extend(text.chars().filter(|c| !c.is_control()));
                }
            }
            _ => {}
        }
    }

    /// The input since the last call (mouse position and buttons as they are now).
    pub fn poll(&mut self) -> Input {
        let size = self.window.inner_size();
        let (w, h) = (self.w, self.h);
        let mouse = self
            .cursor
            .filter(|_| self.focused && size.width > 0 && size.height > 0)
            .map(|(x, y)| {
                (
                    (x * w as f64 / size.width as f64).floor() as i32,
                    (y * h as f64 / size.height as f64).floor() as i32,
                )
            })
            .filter(|&(x, y)| x >= 0 && y >= 0 && x < w && y < h);
        let down = self.frame.down;
        let mut input = std::mem::replace(&mut self.frame, Input { down, ..Default::default() });
        input.mouse = mouse;
        input.focused = self.focused;
        input.shift = self.mods.shift_key();
        input.ctrl = self.mods.control_key() || self.mods.super_key();
        input.alt = self.mods.alt_key();
        if input.pressed[LEFT] {
            let now = Instant::now();
            let pos = mouse.unwrap_or((-100, -100));
            if let Some((t, p)) = self.last_click
                && now.duration_since(t).as_millis() < 400
                && (p.0 - pos.0).abs() < 4
                && (p.1 - pos.1).abs() < 4
            {
                input.double_click = true;
            }
            self.last_click = if input.double_click { None } else { Some((now, pos)) };
        }
        input
    }

    /// Integer scale from logical coordinates to physical window pixels (clamped to 1..=6).
    pub fn pixel_scale(&self) -> i32 {
        let size = self.window.inner_size();
        if size.width == 0 || self.w <= 0 {
            return 1;
        }
        ((size.width as f32 / self.w as f32).round() as i32).clamp(1, 6)
    }

    /// Scales the bitmap up to the window's size in device pixels and shows it, unless it is the
    /// same as last time.
    pub fn present(&mut self, frame: &Bitmap) -> Result<()> {
        debug_assert_eq!((frame.w, frame.h), (self.w, self.h));
        if !self.dirty && self.shown == frame.px {
            return Ok(());
        }
        self.dirty = false;
        self.shown.clone_from(&frame.px);
        let size = self.window.inner_size();
        let (Some(ow), Some(oh)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else {
            return Ok(()); // minimized
        };
        self.surface.resize(ow, oh).map_err(|e| anyhow!("softbuffer: {e}"))?;
        let (ow, oh) = (ow.get() as usize, oh.get() as usize);
        let (w, h) = (frame.buf_w() as usize, frame.buf_h() as usize);
        let mut buf = self.surface.buffer_mut().map_err(|e| anyhow!("softbuffer: {e}"))?;
        if w == ow && h == oh {
            for (o, &p) in buf.iter_mut().zip(&frame.px) {
                *o = p & 0x00ff_ffff;
            }
            return buf.present().map_err(|e| anyhow!("softbuffer: {e}"));
        }
        if self.x_map.len() != ow || self.x_map.last().copied().unwrap_or(0) >= w {
            self.x_map = (0..ow).map(|x| x * w / ow).collect();
        }
        let mut prev_src = usize::MAX;
        for y in 0..oh {
            let src = y * h / oh;
            let start = y * ow;
            if src == prev_src {
                // same source row as the line above: copy it
                buf.copy_within(start - ow..start, start);
            } else {
                let row = &frame.px[src * w..(src + 1) * w];
                for (o, &sx) in buf[start..start + ow].iter_mut().zip(&self.x_map) {
                    *o = row[sx] & 0x00ff_ffff;
                }
                prev_src = src;
            }
        }
        buf.present().map_err(|e| anyhow!("softbuffer: {e}"))
    }
}
