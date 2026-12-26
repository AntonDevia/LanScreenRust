use crate::stream::{Input, tile_size};
use serde::Deserialize;
use std::collections::HashSet;
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    UI::{
        Input::KeyboardAndMouse::*,
        WindowsAndMessaging::{
            GA_ROOT, GetAncestor, GetForegroundWindow, GetSystemMetrics, GetWindowRect, IsIconic,
            IsWindowVisible, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
            SM_YVIRTUALSCREEN, SetForegroundWindow, WindowFromPoint,
        },
    },
};

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Move {
        x: f64,
        y: f64,
    },
    Button {
        x: f64,
        y: f64,
        button: u8,
        down: bool,
    },
    Wheel {
        x: f64,
        y: f64,
        delta: i32,
    },
    Key {
        code: String,
        down: bool,
    },
    Reset,
}

#[derive(Default)]
pub struct Held {
    keys: HashSet<u16>,
    buttons: HashSet<u8>,
}

impl Drop for Held {
    fn drop(&mut self) {
        self.reset();
    }
}

impl Held {
    fn reset(&mut self) {
        for key in self.keys.drain() {
            keyboard(key, false);
        }
        for button in self.buttons.drain() {
            mouse_button(button, false);
        }
    }

    pub fn apply(&mut self, source: &Input, height: u32, event: Event) {
        match event {
            Event::Reset => self.reset(),
            Event::Key { code, down } => {
                let Some(key) = scan_code(&code) else { return };
                if down {
                    if let Input::Window(id) = source
                        && unsafe { GetForegroundWindow() } != *id as HWND
                    {
                        return;
                    }
                    if keyboard(key, true) {
                        self.keys.insert(key);
                    }
                } else if self.keys.remove(&key) {
                    keyboard(key, false);
                }
            }
            Event::Move { x, y } => {
                move_cursor(source, height, x, y, false);
            }
            Event::Button { x, y, button, down } => {
                let inside = move_cursor(source, height, x, y, down);
                if down && inside && mouse_button(button, true) {
                    self.buttons.insert(button);
                } else if !down && self.buttons.remove(&button) {
                    mouse_button(button, false);
                }
            }
            Event::Wheel { x, y, delta } => {
                if move_cursor(source, height, x, y, false) {
                    mouse(MOUSEEVENTF_WHEEL, 0, 0, delta.clamp(-1200, 1200) as u32);
                }
            }
        }
    }
}

// Reverse the encoder's aspect-fit and tile layout, excluding black bars.
fn point(source: &Input, height: u32, x: f64, y: f64) -> Option<POINT> {
    if !(0.0..1.0).contains(&x) || !(0.0..1.0).contains(&y) {
        return None;
    }
    let width = height * 16 / 9;
    let (mut x, mut y) = (x * width as f64, y * height as f64);
    let (w, h, rect) = match source {
        Input::Single(m) => (width, height, (m.x, m.y, m.width, m.height)),
        Input::Tiled(monitors) => {
            let (cols, w, h) = tile_size(monitors.len(), width, height);
            let (col, row) = (x as u32 / w, y as u32 / h);
            if col >= cols {
                return None;
            }
            let m = monitors.get((row * cols + col) as usize)?;
            x -= (col * w) as f64;
            y -= (row * h) as f64;
            (w, h, (m.x, m.y, m.width, m.height))
        }
        Input::Window(id) => {
            let hwnd = *id as HWND;
            let mut r = RECT::default();
            if unsafe {
                IsWindowVisible(hwnd) == 0
                    || IsIconic(hwnd) != 0
                    || GetWindowRect(hwnd, &mut r) == 0
            } {
                return None;
            }
            (
                width,
                height,
                (r.left, r.top, r.right - r.left, r.bottom - r.top),
            )
        }
        Input::Test => return None,
    };
    let (left, top, sw, sh) = rect;
    if sw <= 0 || sh <= 0 {
        return None;
    }
    let scale = (w as f64 / sw as f64).min(h as f64 / sh as f64);
    let x = (x - w as f64 / 2.0) / scale + sw as f64 / 2.0;
    let y = (y - h as f64 / 2.0) / scale + sh as f64 / 2.0;
    if !(0.0..sw as f64).contains(&x) || !(0.0..sh as f64).contains(&y) {
        return None;
    }
    Some(POINT {
        x: left + x as i32,
        y: top + y as i32,
    })
}

fn move_cursor(source: &Input, height: u32, x: f64, y: f64, focus: bool) -> bool {
    let Some(point) = point(source, height, x, y) else {
        return false;
    };
    if let Input::Window(id) = source {
        let window = *id as HWND;
        if unsafe { GetAncestor(WindowFromPoint(point), GA_ROOT) } != window {
            return false;
        }
        if focus && unsafe { GetForegroundWindow() } != window {
            unsafe { SetForegroundWindow(window) };
        }
    }
    let (left, top, width, height) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    let (x, y) = (point.x - left, point.y - top);
    if !(0..width).contains(&x) || !(0..height).contains(&y) {
        return false;
    }
    let absolute = |pos: i32, size: i32| ((pos as f64 + 0.5) * 65536.0 / size as f64) as i32;
    mouse(
        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        absolute(x, width),
        absolute(y, height),
        0,
    )
}

fn mouse_button(button: u8, down: bool) -> bool {
    let flags = match (button, down) {
        (0, true) => MOUSEEVENTF_LEFTDOWN,
        (0, false) => MOUSEEVENTF_LEFTUP,
        (1, true) => MOUSEEVENTF_MIDDLEDOWN,
        (1, false) => MOUSEEVENTF_MIDDLEUP,
        (2, true) => MOUSEEVENTF_RIGHTDOWN,
        (2, false) => MOUSEEVENTF_RIGHTUP,
        _ => return false,
    };
    mouse(flags, 0, 0, 0)
}

fn mouse(flags: u32, dx: i32, dy: i32, data: u32) -> bool {
    send(INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data,
                dwFlags: flags,
                ..Default::default()
            },
        },
    })
}

fn keyboard(scan: u16, down: bool) -> bool {
    let mut flags = KEYEVENTF_SCANCODE;
    if scan > 255 {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    send(INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wScan: scan & 255,
                dwFlags: flags,
                ..Default::default()
            },
        },
    })
}

fn send(input: INPUT) -> bool {
    unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) == 1 }
}

// Physical key positions let Windows apply the host's current keyboard layout.
fn scan_code(code: &str) -> Option<u16> {
    for (prefix, row, start) in [
        ("Digit", "1234567890", 0x02),
        ("Key", "QWERTYUIOP", 0x10),
        ("Key", "ASDFGHJKL", 0x1e),
        ("Key", "ZXCVBNM", 0x2c),
    ] {
        if let Some(key) = code.strip_prefix(prefix)
            && key.len() == 1
            && let Some(index) = row.find(key)
        {
            return Some(start + index as u16);
        }
    }
    Some(match code {
        "Escape" => 0x01,
        "Minus" => 0x0c,
        "Equal" => 0x0d,
        "Backspace" => 0x0e,
        "Tab" => 0x0f,
        "BracketLeft" => 0x1a,
        "BracketRight" => 0x1b,
        "Enter" => 0x1c,
        "ControlLeft" => 0x1d,
        "Semicolon" => 0x27,
        "Quote" => 0x28,
        "Backquote" => 0x29,
        "ShiftLeft" => 0x2a,
        "Backslash" => 0x2b,
        "Comma" => 0x33,
        "Period" => 0x34,
        "Slash" => 0x35,
        "ShiftRight" => 0x36,
        "AltLeft" => 0x38,
        "Space" => 0x39,
        "CapsLock" => 0x3a,
        "F1" => 0x3b,
        "F2" => 0x3c,
        "F3" => 0x3d,
        "F4" => 0x3e,
        "F5" => 0x3f,
        "F6" => 0x40,
        "F7" => 0x41,
        "F8" => 0x42,
        "F9" => 0x43,
        "F10" => 0x44,
        "F11" => 0x57,
        "F12" => 0x58,
        "ControlRight" => 0x11d,
        "AltRight" => 0x138,
        "Home" => 0x147,
        "ArrowUp" => 0x148,
        "PageUp" => 0x149,
        "ArrowLeft" => 0x14b,
        "ArrowRight" => 0x14d,
        "End" => 0x14f,
        "ArrowDown" => 0x150,
        "PageDown" => 0x151,
        "Insert" => 0x152,
        "Delete" => 0x153,
        "MetaLeft" => 0x15b,
        "MetaRight" => 0x15c,
        "NumpadEnter" => 0x11c,
        "NumpadDivide" => 0x135,
        "NumpadMultiply" => 0x37,
        "NumpadAdd" => 0x4e,
        "NumpadSubtract" => 0x4a,
        "NumpadDecimal" => 0x53,
        "Numpad0" => 0x52,
        "Numpad1" => 0x4f,
        "Numpad2" => 0x50,
        "Numpad3" => 0x51,
        "Numpad4" => 0x4b,
        "Numpad5" => 0x4c,
        "Numpad6" => 0x4d,
        "Numpad7" => 0x47,
        "Numpad8" => 0x48,
        "Numpad9" => 0x49,
        "NumLock" => 0x45,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::Monitor;

    fn monitor(x: i32) -> Monitor {
        Monitor {
            id: 1,
            name: String::new(),
            x,
            y: 0,
            width: 1920,
            height: 1080,
            refresh_hz: None,
        }
    }

    #[test]
    fn maps_negative_desktop_coordinates_and_ignores_padding() {
        let source = Input::Tiled(vec![monitor(-1920), monitor(0)]);
        let left = point(&source, 1080, 0.25, 0.5).unwrap();
        assert_eq!((left.x, left.y), (-960, 540));
        let right = point(&source, 1080, 0.75, 0.5).unwrap();
        assert_eq!((right.x, right.y), (960, 540));
        assert!(point(&source, 1080, 0.5, 0.1).is_none());
        assert!(point(&source, 1080, 1.0, 0.5).is_none());
        assert_eq!(scan_code("KeyA"), Some(0x1e));
        assert_eq!(scan_code("ArrowDown"), Some(0x150));
        assert_eq!(scan_code("Unknown"), None);
    }
}
