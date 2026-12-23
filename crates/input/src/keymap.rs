//! Keyboard keycode mapping.
//!
//! The wire carries **USB HID usage codes** (Keyboard/Keypad page 0x07) so the
//! representation is layout- and OS-neutral. Each host backend maps them to its
//! native keycodes: [`hid_to_macos`] (Carbon virtual keycodes) and
//! [`hid_to_x_keycode`] (X11, evdev+8). v1 covers the common keys; unmapped
//! usages return `None` and the backend drops them (documented limitation).

/// Map a USB HID keyboard usage code to a macOS virtual keycode (`CGKeyCode`).
///
/// Returns `None` for usages outside the v1 common set.
#[cfg(target_os = "macos")]
pub fn hid_to_macos(hid: u32) -> Option<u16> {
    let code: u16 = match hid {
        // Letters a..z (HID 0x04..0x1D)
        0x04 => 0,  // a
        0x05 => 11, // b
        0x06 => 8,  // c
        0x07 => 2,  // d
        0x08 => 14, // e
        0x09 => 3,  // f
        0x0A => 5,  // g
        0x0B => 4,  // h
        0x0C => 34, // i
        0x0D => 38, // j
        0x0E => 40, // k
        0x0F => 37, // l
        0x10 => 46, // m
        0x11 => 45, // n
        0x12 => 31, // o
        0x13 => 35, // p
        0x14 => 12, // q
        0x15 => 15, // r
        0x16 => 1,  // s
        0x17 => 17, // t
        0x18 => 32, // u
        0x19 => 9,  // v
        0x1A => 13, // w
        0x1B => 7,  // x
        0x1C => 16, // y
        0x1D => 6,  // z
        // Digits 1..9 0 (HID 0x1E..0x27)
        0x1E => 18,
        0x1F => 19,
        0x20 => 20,
        0x21 => 21,
        0x22 => 23,
        0x23 => 22,
        0x24 => 26,
        0x25 => 28,
        0x26 => 25,
        0x27 => 29,
        // Control / whitespace
        0x28 => 36, // Return
        0x29 => 53, // Escape
        0x2A => 51, // Backspace (Delete)
        0x2B => 48, // Tab
        0x2C => 49, // Space
        // Punctuation
        0x2D => 27, // -
        0x2E => 24, // =
        0x2F => 33, // [
        0x30 => 30, // ]
        0x31 => 42, // \
        0x33 => 41, // ;
        0x34 => 39, // '
        0x35 => 50, // `
        0x36 => 43, // ,
        0x37 => 47, // .
        0x38 => 44, // /
        0x39 => 57, // CapsLock
        // Function row F1..F12 (HID 0x3A..0x45)
        0x3A => 122,
        0x3B => 120,
        0x3C => 99,
        0x3D => 118,
        0x3E => 96,
        0x3F => 97,
        0x40 => 98,
        0x41 => 100,
        0x42 => 101,
        0x43 => 109,
        0x44 => 103,
        0x45 => 111,
        // Special / system keys. macOS has no PrintScreen/ScrollLock/Pause; map
        // them to the extended function keys they physically share on Apple
        // keyboards, and Insert to Help (its Mac equivalent).
        0x46 => 105, // PrintScreen -> F13
        0x47 => 107, // ScrollLock  -> F14
        0x48 => 113, // Pause       -> F15
        0x49 => 114, // Insert      -> Help
        0x65 => 110, // Application (Menu)
        // Extended function row F13..F20 (HID 0x68..0x6F).
        0x68 => 105, // F13
        0x69 => 107, // F14
        0x6A => 113, // F15
        0x6B => 106, // F16
        0x6C => 64,  // F17
        0x6D => 79,  // F18
        0x6E => 80,  // F19
        0x6F => 90,  // F20
        // Navigation
        0x4A => 115, // Home
        0x4B => 116, // PageUp
        0x4C => 117, // Delete Forward
        0x4D => 119, // End
        0x4E => 121, // PageDown
        0x4F => 124, // Right
        0x50 => 123, // Left
        0x51 => 125, // Down
        0x52 => 126, // Up
        // Keypad (HID 0x53..0x63, 0x67)
        0x53 => 71, // NumLock/Clear
        0x54 => 75, // KP /
        0x55 => 67, // KP *
        0x56 => 78, // KP -
        0x57 => 69, // KP +
        0x58 => 76, // KP Enter
        0x59 => 83, // KP 1
        0x5A => 84, // KP 2
        0x5B => 85, // KP 3
        0x5C => 86, // KP 4
        0x5D => 87, // KP 5
        0x5E => 88, // KP 6
        0x5F => 89, // KP 7
        0x60 => 91, // KP 8
        0x61 => 92, // KP 9
        0x62 => 82, // KP 0
        0x63 => 65, // KP .
        0x67 => 81, // KP =
        // Modifiers
        0xE0 => 59, // Left Control
        0xE1 => 56, // Left Shift
        0xE2 => 58, // Left Option (Alt)
        0xE3 => 55, // Left Command (GUI)
        0xE4 => 62, // Right Control
        0xE5 => 60, // Right Shift
        0xE6 => 61, // Right Option
        0xE7 => 54, // Right Command
        _ => return None,
    };
    Some(code)
}

/// Map a USB HID keyboard usage code to an X11 keycode.
///
/// On Xorg with the evdev driver, an X keycode is the Linux evdev key code + 8.
/// Returns `None` for usages outside the v1 common set.
#[cfg(target_os = "linux")]
pub fn hid_to_x_keycode(hid: u32) -> Option<u8> {
    hid_to_evdev(hid).map(|evdev| (evdev + 8) as u8)
}

/// Map a USB HID keyboard usage code to a Linux **evdev** key code
/// (`input-event-codes.h`), for the uinput backend. Returns `None` for usages
/// outside the v1 common set.
#[cfg(target_os = "linux")]
pub fn hid_to_evdev(hid: u32) -> Option<u16> {
    let evdev: u16 = match hid {
        0x04 => 30,
        0x05 => 48,
        0x06 => 46,
        0x07 => 32,
        0x08 => 18,
        0x09 => 33,
        0x0A => 34,
        0x0B => 35,
        0x0C => 23,
        0x0D => 36,
        0x0E => 37,
        0x0F => 38,
        0x10 => 50,
        0x11 => 49,
        0x12 => 24,
        0x13 => 25,
        0x14 => 16,
        0x15 => 19,
        0x16 => 31,
        0x17 => 20,
        0x18 => 22,
        0x19 => 47,
        0x1A => 17,
        0x1B => 45,
        0x1C => 21,
        0x1D => 44,
        0x1E => 2,
        0x1F => 3,
        0x20 => 4,
        0x21 => 5,
        0x22 => 6,
        0x23 => 7,
        0x24 => 8,
        0x25 => 9,
        0x26 => 10,
        0x27 => 11,
        0x28 => 28, // Enter
        0x29 => 1,  // Esc
        0x2A => 14, // Backspace
        0x2B => 15, // Tab
        0x2C => 57, // Space
        0x2D => 12,
        0x2E => 13,
        0x2F => 26,
        0x30 => 27,
        0x31 => 43,
        0x33 => 39,
        0x34 => 40,
        0x35 => 41,
        0x36 => 51,
        0x37 => 52,
        0x38 => 53,
        0x39 => 58, // CapsLock
        0x3A => 59, // F1
        0x3B => 60,
        0x3C => 61,
        0x3D => 62,
        0x3E => 63,
        0x3F => 64,
        0x40 => 65,
        0x41 => 66,
        0x42 => 67,
        0x43 => 68,
        0x44 => 87, // F11
        0x45 => 88, // F12
        // Special / system keys (Linux evdev codes).
        0x46 => 99,  // PrintScreen (SYSRQ)
        0x47 => 70,  // ScrollLock
        0x48 => 119, // Pause
        0x49 => 110, // Insert
        0x65 => 127, // Application/Menu (Compose)
        // Extended function row F13..F24 (HID 0x68..0x73) -> KEY_F13..KEY_F24.
        0x68 => 183, // F13
        0x69 => 184,
        0x6A => 185,
        0x6B => 186,
        0x6C => 187,
        0x6D => 188,
        0x6E => 189,
        0x6F => 190,
        0x70 => 191,
        0x71 => 192,
        0x72 => 193,
        0x73 => 194, // F24
        0x4A => 102, // Home
        0x4B => 104, // PageUp
        0x4C => 111, // Delete
        0x4D => 107, // End
        0x4E => 109, // PageDown
        0x4F => 106, // Right
        0x50 => 105, // Left
        0x51 => 108, // Down
        0x52 => 103, // Up
        // Keypad (HID 0x53..0x63, 0x67) -> Linux evdev codes
        0x53 => 69,  // NumLock
        0x54 => 98,  // KP /
        0x55 => 55,  // KP *
        0x56 => 74,  // KP -
        0x57 => 78,  // KP +
        0x58 => 96,  // KP Enter
        0x59 => 79,  // KP 1
        0x5A => 80,  // KP 2
        0x5B => 81,  // KP 3
        0x5C => 75,  // KP 4
        0x5D => 76,  // KP 5
        0x5E => 77,  // KP 6
        0x5F => 71,  // KP 7
        0x60 => 72,  // KP 8
        0x61 => 73,  // KP 9
        0x62 => 82,  // KP 0
        0x63 => 83,  // KP .
        0x67 => 117, // KP =
        0xE0 => 29,  // LeftCtrl
        0xE1 => 42,  // LeftShift
        0xE2 => 56,  // LeftAlt
        0xE3 => 125, // LeftMeta
        0xE4 => 97,  // RightCtrl
        0xE5 => 54,  // RightShift
        0xE6 => 100, // RightAlt
        0xE7 => 126, // RightMeta
        _ => return None,
    };
    Some(evdev)
}

/// Map a USB HID keyboard usage code to a Windows PS/2 Set-1 hardware scancode
/// and whether `KEYEVENTF_EXTENDEDKEY` (`0xE0` prefix) is required.
///
/// Using hardware scancodes (`KEYEVENTF_SCANCODE`) makes typing layout-aware on
/// the host (e.g. AZERTY/QWERTZ/Dvorak Windows hosts produce the expected key)
/// and works reliably in games, elevated apps, and RDP/VM consoles.
#[cfg(any(target_os = "windows", test))]
pub fn hid_to_windows_scancode(hid: u32) -> Option<(u16, bool)> {
    let pair: (u16, bool) = match hid {
        // Letters a..z (HID 0x04..0x1D)
        0x04 => (0x1E, false), // a
        0x05 => (0x30, false), // b
        0x06 => (0x2E, false), // c
        0x07 => (0x20, false), // d
        0x08 => (0x12, false), // e
        0x09 => (0x21, false), // f
        0x0A => (0x22, false), // g
        0x0B => (0x23, false), // h
        0x0C => (0x17, false), // i
        0x0D => (0x24, false), // j
        0x0E => (0x25, false), // k
        0x0F => (0x26, false), // l
        0x10 => (0x32, false), // m
        0x11 => (0x31, false), // n
        0x12 => (0x18, false), // o
        0x13 => (0x19, false), // p
        0x14 => (0x10, false), // q
        0x15 => (0x13, false), // r
        0x16 => (0x1F, false), // s
        0x17 => (0x14, false), // t
        0x18 => (0x16, false), // u
        0x19 => (0x2F, false), // v
        0x1A => (0x11, false), // w
        0x1B => (0x2D, false), // x
        0x1C => (0x15, false), // y
        0x1D => (0x2C, false), // z
        // Digits 1..9 0 (HID 0x1E..0x27)
        0x1E => (0x02, false),
        0x1F => (0x03, false),
        0x20 => (0x04, false),
        0x21 => (0x05, false),
        0x22 => (0x06, false),
        0x23 => (0x07, false),
        0x24 => (0x08, false),
        0x25 => (0x09, false),
        0x26 => (0x0A, false),
        0x27 => (0x0B, false),
        // Control / whitespace
        0x28 => (0x1C, false), // Return
        0x29 => (0x01, false), // Escape
        0x2A => (0x0E, false), // Backspace
        0x2B => (0x0F, false), // Tab
        0x2C => (0x39, false), // Space
        // Punctuation
        0x2D => (0x0C, false), // -
        0x2E => (0x0D, false), // =
        0x2F => (0x1A, false), // [
        0x30 => (0x1B, false), // ]
        0x31 => (0x2B, false), // \
        0x33 => (0x27, false), // ;
        0x34 => (0x28, false), // '
        0x35 => (0x29, false), // `
        0x36 => (0x33, false), // ,
        0x37 => (0x34, false), // .
        0x38 => (0x35, false), // /
        0x39 => (0x3A, false), // CapsLock
        // Function row F1..F12 (HID 0x3A..0x45)
        0x3A => (0x3B, false), // F1
        0x3B => (0x3C, false), // F2
        0x3C => (0x3D, false), // F3
        0x3D => (0x3E, false), // F4
        0x3E => (0x3F, false), // F5
        0x3F => (0x40, false), // F6
        0x40 => (0x41, false), // F7
        0x41 => (0x42, false), // F8
        0x42 => (0x43, false), // F9
        0x43 => (0x44, false), // F10
        0x44 => (0x57, false), // F11
        0x45 => (0x58, false), // F12
        // Special / system keys
        0x46 => (0x37, true),  // PrintScreen (E0 37)
        0x47 => (0x46, false), // ScrollLock
        0x48 => (0x45, false), // Pause
        0x49 => (0x52, true),  // Insert
        0x65 => (0x5D, true),  // Application / Context Menu
        // Extended function row F13..F24
        0x68 => (0x64, false), // F13
        0x69 => (0x65, false), // F14
        0x6A => (0x66, false), // F15
        0x6B => (0x67, false), // F16
        0x6C => (0x68, false), // F17
        0x6D => (0x69, false), // F18
        0x6E => (0x6A, false), // F19
        0x6F => (0x6B, false), // F20
        0x70 => (0x6C, false), // F21
        0x71 => (0x6D, false), // F22
        0x72 => (0x6E, false), // F23
        0x73 => (0x76, false), // F24
        // Navigation (all extended)
        0x4A => (0x47, true), // Home
        0x4B => (0x49, true), // PageUp
        0x4C => (0x53, true), // Delete
        0x4D => (0x4F, true), // End
        0x4E => (0x51, true), // PageDown
        0x4F => (0x4D, true), // Right
        0x50 => (0x4B, true), // Left
        0x51 => (0x50, true), // Down
        0x52 => (0x48, true), // Up
        // Keypad (HID 0x53..0x63, 0x67)
        0x53 => (0x45, true),  // NumLock (extended on Win32 SendInput)
        0x54 => (0x35, true),  // KP /
        0x55 => (0x37, false), // KP *
        0x56 => (0x4A, false), // KP -
        0x57 => (0x4E, false), // KP +
        0x58 => (0x1C, true),  // KP Enter
        0x59 => (0x4F, false), // KP 1
        0x5A => (0x50, false), // KP 2
        0x5B => (0x51, false), // KP 3
        0x5C => (0x4B, false), // KP 4
        0x5D => (0x4C, false), // KP 5
        0x5E => (0x4D, false), // KP 6
        0x5F => (0x47, false), // KP 7
        0x60 => (0x48, false), // KP 8
        0x61 => (0x49, false), // KP 9
        0x62 => (0x52, false), // KP 0
        0x63 => (0x53, false), // KP .
        0x67 => (0x59, false), // KP =
        // Modifiers
        0xE0 => (0x1D, false), // Left Control
        0xE1 => (0x2A, false), // Left Shift
        0xE2 => (0x38, false), // Left Alt
        0xE3 => (0x5B, true),  // Left Windows (GUI)
        0xE4 => (0x1D, true),  // Right Control
        0xE5 => (0x36, false), // Right Shift
        0xE6 => (0x38, true),  // Right Alt (AltGr)
        0xE7 => (0x5C, true),  // Right Windows (GUI)
        _ => return None,
    };
    Some(pair)
}

#[cfg(test)]
mod tests {
    #[test]
    fn windows_scancodes_map() {
        use super::hid_to_windows_scancode;
        assert_eq!(hid_to_windows_scancode(0x04), Some((0x1E, false))); // 'a'
        assert_eq!(hid_to_windows_scancode(0x28), Some((0x1C, false))); // Return
        assert_eq!(hid_to_windows_scancode(0x2C), Some((0x39, false))); // Space
        assert_eq!(hid_to_windows_scancode(0x4F), Some((0x4D, true))); // Right arrow (extended)
        assert_eq!(hid_to_windows_scancode(0xE3), Some((0x5B, true))); // Left Win (extended)
        assert_eq!(hid_to_windows_scancode(0xFFFF), None);
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn common_keys_map() {
        use super::hid_to_macos;
        assert_eq!(hid_to_macos(0x04), Some(0)); // 'a'
        assert_eq!(hid_to_macos(0x28), Some(36)); // Return
        assert_eq!(hid_to_macos(0x2C), Some(49)); // Space
        assert_eq!(hid_to_macos(0x4F), Some(124)); // Right arrow
        assert_eq!(hid_to_macos(0xFFFF), None); // unmapped
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn special_keys_map() {
        use super::hid_to_macos;
        assert_eq!(hid_to_macos(0x49), Some(114)); // Insert -> Help
        assert_eq!(hid_to_macos(0x46), Some(105)); // PrintScreen -> F13
        assert_eq!(hid_to_macos(0x68), Some(105)); // F13
        assert_eq!(hid_to_macos(0x6F), Some(90)); // F20
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn special_keys_map() {
        use super::hid_to_x_keycode;
        assert_eq!(hid_to_x_keycode(0x49), Some(118)); // Insert (110 + 8)
        assert_eq!(hid_to_x_keycode(0x46), Some(107)); // PrintScreen (99 + 8)
        assert_eq!(hid_to_x_keycode(0x68), Some(191)); // F13 (183 + 8)
        assert_eq!(hid_to_x_keycode(0x73), Some(202)); // F24 (194 + 8)
        assert_eq!(hid_to_x_keycode(0xFFFF), None); // unmapped
    }
}
