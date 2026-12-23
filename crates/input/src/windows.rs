//! Windows input injection via Win32 `SendInput`.
//!
//! Synthesizes absolute virtual-desktop mouse motion, clicks, vertical/horizontal
//! wheel scrolling, and PS/2 Set-1 hardware scancode keyboard events. Tracks all
//! held keys and mouse buttons so [`Injector::release_all`] leaves no stuck input
//! when a viewer disconnects.

use std::collections::HashSet;
use std::mem::size_of;

use rmd_protocol::input_event::Event as InputEvent;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
    MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WHEEL_DELTA,
};

use crate::{Injector, MonitorRect, keymap};

/// Win32 `SendInput` input injector.
pub struct WindowsInjector {
    monitor_rect: Option<MonitorRect>,
    /// Held scancodes `(scan, extended)` to release on disconnect.
    pressed_keys: HashSet<(u16, bool)>,
    /// Held wire mouse button IDs (`1`=left, `2`=right, `3`=middle).
    pressed_buttons: HashSet<u32>,
}

impl WindowsInjector {
    pub fn new(monitor_rect: Option<MonitorRect>) -> Self {
        Self {
            monitor_rect,
            pressed_keys: HashSet::new(),
            pressed_buttons: HashSet::new(),
        }
    }

    /// Map normalized `[0.0, 1.0]` pointer coordinates on the captured monitor
    /// into Win32 `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK` `[0, 65535]`.
    fn virtual_coords(&self, x: f64, y: f64) -> (i32, i32) {
        let nx = x.clamp(0.0, 1.0);
        let ny = y.clamp(0.0, 1.0);

        let (fx, fy) = if let Some(r) = self.monitor_rect {
            let px = (r.ox + nx * r.mw) / r.dw;
            let py = (r.oy + ny * r.mh) / r.dh;
            (px.clamp(0.0, 1.0), py.clamp(0.0, 1.0))
        } else {
            // Map onto the primary monitor within the virtual desktop so
            // multi-monitor setups with displays left/above the primary still
            // land clicks accurately on the primary display.
            // SAFETY: GetSystemMetrics is thread-safe and takes constant indices.
            let (vx, vy, vw, vh, pw, ph) = unsafe {
                (
                    GetSystemMetrics(SM_XVIRTUALSCREEN) as f64,
                    GetSystemMetrics(SM_YVIRTUALSCREEN) as f64,
                    GetSystemMetrics(SM_CXVIRTUALSCREEN) as f64,
                    GetSystemMetrics(SM_CYVIRTUALSCREEN) as f64,
                    GetSystemMetrics(SM_CXSCREEN) as f64,
                    GetSystemMetrics(SM_CYSCREEN) as f64,
                )
            };
            if vw > 0.0 && vh > 0.0 && pw > 0.0 && ph > 0.0 {
                // Primary monitor origin in virtual screen coords is (0, 0),
                // so its offset from the virtual desktop top-left is (-vx, -vy).
                let px = (-vx + nx * pw) / vw;
                let py = (-vy + ny * ph) / vh;
                (px.clamp(0.0, 1.0), py.clamp(0.0, 1.0))
            } else {
                (nx, ny)
            }
        };

        ((fx * 65535.0).round() as i32, (fy * 65535.0).round() as i32)
    }

    fn send_inputs(inputs: &[INPUT]) -> anyhow::Result<()> {
        if inputs.is_empty() {
            return Ok(());
        }
        // SAFETY: `inputs` is a valid contiguous slice of `INPUT` structs.
        let sent = unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                size_of::<INPUT>() as i32,
            )
        };
        if sent == 0 {
            tracing::trace!("SendInput returned 0 (UIPI/UAC desktop or secure desktop active)");
        }
        Ok(())
    }

    fn mouse_input(dx: i32, dy: i32, mouse_data: u32, flags: u32) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: mouse_data,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn key_input(scan: u16, extended: bool, pressed: bool) -> INPUT {
        let mut flags = KEYEVENTF_SCANCODE;
        if extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if !pressed {
            flags |= KEYEVENTF_KEYUP;
        }
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: 0,
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }
}

impl Injector for WindowsInjector {
    fn inject(&mut self, event: &InputEvent) -> anyhow::Result<()> {
        match event {
            InputEvent::MouseMove(mv) => {
                let (dx, dy) = self.virtual_coords(mv.x, mv.y);
                let input = Self::mouse_input(
                    dx,
                    dy,
                    0,
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                );
                Self::send_inputs(&[input])?;
            }
            InputEvent::MouseButton(b) => {
                let (dx, dy) = self.virtual_coords(b.x, b.y);
                // proto: 1=Left, 2=Right, 3=Middle
                let (btn_id, btn_flag) = match (b.button, b.pressed) {
                    (2, true) => (2, MOUSEEVENTF_RIGHTDOWN),
                    (2, false) => (2, MOUSEEVENTF_RIGHTUP),
                    (3, true) => (3, MOUSEEVENTF_MIDDLEDOWN),
                    (3, false) => (3, MOUSEEVENTF_MIDDLEUP),
                    (_, true) => (1, MOUSEEVENTF_LEFTDOWN),
                    (_, false) => (1, MOUSEEVENTF_LEFTUP),
                };
                if b.pressed {
                    self.pressed_buttons.insert(btn_id);
                } else {
                    self.pressed_buttons.remove(&btn_id);
                }
                let input = Self::mouse_input(
                    dx,
                    dy,
                    0,
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | btn_flag,
                );
                Self::send_inputs(&[input])?;
            }
            InputEvent::MouseScroll(s) => {
                let mut inputs = Vec::with_capacity(2);
                // Convert wire scroll delta into Windows WHEEL_DELTA units (120 per notch).
                if s.dy.abs() > f64::EPSILON {
                    let delta = (s.dy * (WHEEL_DELTA as f64) / 3.0)
                        .clamp(-(WHEEL_DELTA as f64 * 10.0), WHEEL_DELTA as f64 * 10.0)
                        .round() as i32;
                    let delta = if delta == 0 {
                        if s.dy > 0.0 {
                            WHEEL_DELTA as i32 / 2
                        } else {
                            -(WHEEL_DELTA as i32 / 2)
                        }
                    } else {
                        delta
                    };
                    inputs.push(Self::mouse_input(0, 0, delta as u32, MOUSEEVENTF_WHEEL));
                }
                if s.dx.abs() > f64::EPSILON {
                    let delta = (s.dx * (WHEEL_DELTA as f64) / 3.0)
                        .clamp(-(WHEEL_DELTA as f64 * 10.0), WHEEL_DELTA as f64 * 10.0)
                        .round() as i32;
                    let delta = if delta == 0 {
                        if s.dx > 0.0 {
                            WHEEL_DELTA as i32 / 2
                        } else {
                            -(WHEEL_DELTA as i32 / 2)
                        }
                    } else {
                        delta
                    };
                    inputs.push(Self::mouse_input(0, 0, delta as u32, MOUSEEVENTF_HWHEEL));
                }
                Self::send_inputs(&inputs)?;
            }
            InputEvent::Key(k) => {
                let Some((scan, extended)) = keymap::hid_to_windows_scancode(k.hid_usage) else {
                    tracing::trace!(hid = k.hid_usage, "unmapped key usage; dropped");
                    return Ok(());
                };
                if k.pressed {
                    self.pressed_keys.insert((scan, extended));
                } else {
                    self.pressed_keys.remove(&(scan, extended));
                }
                Self::send_inputs(&[Self::key_input(scan, extended, k.pressed)])?;
            }
        }
        Ok(())
    }

    fn release_all(&mut self) {
        let mut inputs = Vec::new();
        for (scan, extended) in self.pressed_keys.drain() {
            inputs.push(Self::key_input(scan, extended, false));
        }
        for btn in self.pressed_buttons.drain() {
            let flag = match btn {
                2 => MOUSEEVENTF_RIGHTUP,
                3 => MOUSEEVENTF_MIDDLEUP,
                _ => MOUSEEVENTF_LEFTUP,
            };
            inputs.push(Self::mouse_input(0, 0, 0, flag));
        }
        if !inputs.is_empty() {
            tracing::debug!(count = inputs.len(), "Win32: releasing held keys/buttons");
            let _ = Self::send_inputs(&inputs);
        }
    }
}
