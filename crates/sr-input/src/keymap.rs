//! Keyboard mapping helpers.

/// `(macOS virtual key code, USB HID keyboard usage)` for every mapped key.
/// Keys are physical positions; the host applies its own keyboard layout.
#[rustfmt::skip]
const MAC_HID: &[(u16, u16)] = &[
    (0x00, 0x04), (0x01, 0x16), (0x02, 0x07), (0x03, 0x09), (0x04, 0x0B), (0x05, 0x0A), (0x06, 0x1D), (0x07, 0x1B), (0x08, 0x06), (0x09, 0x19), (0x0A, 0x64), (0x0B, 0x05), (0x0C, 0x14), (0x0D, 0x1A), (0x0E, 0x08), (0x0F, 0x15),
    (0x10, 0x1C), (0x11, 0x17), (0x12, 0x1E), (0x13, 0x1F), (0x14, 0x20), (0x15, 0x21), (0x16, 0x23), (0x17, 0x22), (0x18, 0x2E), (0x19, 0x26), (0x1A, 0x24), (0x1B, 0x2D), (0x1C, 0x25), (0x1D, 0x27), (0x1E, 0x30), (0x1F, 0x12),
    (0x20, 0x18), (0x21, 0x2F), (0x22, 0x0C), (0x23, 0x13), (0x24, 0x28), (0x25, 0x0F), (0x26, 0x0D), (0x27, 0x34), (0x28, 0x0E), (0x29, 0x33), (0x2A, 0x31), (0x2B, 0x36), (0x2C, 0x38), (0x2D, 0x11), (0x2E, 0x10), (0x2F, 0x37),
    (0x30, 0x2B), (0x31, 0x2C), (0x32, 0x35), (0x33, 0x2A), (0x35, 0x29), (0x36, 0xE7), (0x37, 0xE3), (0x38, 0xE1), (0x39, 0x39), (0x3A, 0xE2), (0x3B, 0xE0), (0x3C, 0xE5), (0x3D, 0xE6), (0x3E, 0xE4),
    (0x40, 0x6C), (0x41, 0x63), (0x43, 0x55), (0x45, 0x57), (0x47, 0x53), (0x48, 0x80), (0x49, 0x81), (0x4A, 0x7F), (0x4B, 0x54), (0x4C, 0x58), (0x4E, 0x56), (0x4F, 0x6D),
    (0x50, 0x6E), (0x51, 0x67), (0x52, 0x62), (0x53, 0x59), (0x54, 0x5A), (0x55, 0x5B), (0x56, 0x5C), (0x57, 0x5D), (0x58, 0x5E), (0x59, 0x5F), (0x5A, 0x6F), (0x5B, 0x60), (0x5C, 0x61),
    (0x60, 0x3E), (0x61, 0x3F), (0x62, 0x40), (0x63, 0x3C), (0x64, 0x41), (0x65, 0x42), (0x67, 0x44), (0x69, 0x68), (0x6A, 0x6B), (0x6B, 0x69), (0x6D, 0x43), (0x6E, 0x65), (0x6F, 0x45),
    (0x71, 0x6A), (0x72, 0x49), (0x73, 0x4A), (0x74, 0x4B), (0x75, 0x4C), (0x76, 0x3D), (0x77, 0x4D), (0x78, 0x3B), (0x79, 0x4E), (0x7A, 0x3A), (0x7B, 0x50), (0x7C, 0x4F), (0x7D, 0x51), (0x7E, 0x52),
];

/// HID usage for a macOS virtual key code.
pub fn hid_from_mac(vk: u16) -> Option<u16> {
    MAC_HID.iter().find(|(m, _)| *m == vk).map(|&(_, h)| h)
}

/// macOS virtual key code for a HID usage.
pub fn mac_from_hid(hid: u16) -> Option<u16> {
    MAC_HID.iter().find(|(_, h)| *h == hid).map(|&(m, _)| m)
}

#[cfg(feature = "winit")]
use winit::keyboard::KeyCode;

/// Map a HID usage (keyboard page) to a coarse name (for debugging).
pub fn hid_name(hid: u16) -> &'static str {
    match hid {
        0x04 => "A",
        0x05 => "B",
        0x28 => "Enter",
        0x29 => "Escape",
        0x2C => "Space",
        0x4F => "Right",
        0x50 => "Left",
        0x51 => "Down",
        0x52 => "Up",
        _ => "Key",
    }
}

#[cfg(feature = "winit")]
/// Map a winit `KeyCode` to a USB HID keyboard usage id.
pub fn hid_usage_from_winit(keycode: KeyCode) -> Option<u16> {
    Some(match keycode {
        KeyCode::KeyA => 0x04,
        KeyCode::KeyB => 0x05,
        KeyCode::KeyC => 0x06,
        KeyCode::KeyD => 0x07,
        KeyCode::KeyE => 0x08,
        KeyCode::KeyF => 0x09,
        KeyCode::KeyG => 0x0A,
        KeyCode::KeyH => 0x0B,
        KeyCode::KeyI => 0x0C,
        KeyCode::KeyJ => 0x0D,
        KeyCode::KeyK => 0x0E,
        KeyCode::KeyL => 0x0F,
        KeyCode::KeyM => 0x10,
        KeyCode::KeyN => 0x11,
        KeyCode::KeyO => 0x12,
        KeyCode::KeyP => 0x13,
        KeyCode::KeyQ => 0x14,
        KeyCode::KeyR => 0x15,
        KeyCode::KeyS => 0x16,
        KeyCode::KeyT => 0x17,
        KeyCode::KeyU => 0x18,
        KeyCode::KeyV => 0x19,
        KeyCode::KeyW => 0x1A,
        KeyCode::KeyX => 0x1B,
        KeyCode::KeyY => 0x1C,
        KeyCode::KeyZ => 0x1D,
        KeyCode::Digit1 => 0x1E,
        KeyCode::Digit2 => 0x1F,
        KeyCode::Digit3 => 0x20,
        KeyCode::Digit4 => 0x21,
        KeyCode::Digit5 => 0x22,
        KeyCode::Digit6 => 0x23,
        KeyCode::Digit7 => 0x24,
        KeyCode::Digit8 => 0x25,
        KeyCode::Digit9 => 0x26,
        KeyCode::Digit0 => 0x27,
        KeyCode::Enter => 0x28,
        KeyCode::Escape => 0x29,
        KeyCode::Backspace => 0x2A,
        KeyCode::Tab => 0x2B,
        KeyCode::Space => 0x2C,
        KeyCode::Minus => 0x2D,
        KeyCode::Equal => 0x2E,
        KeyCode::BracketLeft => 0x2F,
        KeyCode::BracketRight => 0x30,
        KeyCode::Backslash => 0x31,
        KeyCode::Semicolon => 0x33,
        KeyCode::Quote => 0x34,
        KeyCode::Backquote => 0x35,
        KeyCode::Comma => 0x36,
        KeyCode::Period => 0x37,
        KeyCode::Slash => 0x38,
        KeyCode::CapsLock => 0x39,
        KeyCode::F1 => 0x3A,
        KeyCode::F2 => 0x3B,
        KeyCode::F3 => 0x3C,
        KeyCode::F4 => 0x3D,
        KeyCode::F5 => 0x3E,
        KeyCode::F6 => 0x3F,
        KeyCode::F7 => 0x40,
        KeyCode::F8 => 0x41,
        KeyCode::F9 => 0x42,
        KeyCode::F10 => 0x43,
        KeyCode::F11 => 0x44,
        KeyCode::F12 => 0x45,
        KeyCode::PrintScreen => 0x46,
        KeyCode::ScrollLock => 0x47,
        KeyCode::Pause => 0x48,
        KeyCode::Insert => 0x49,
        KeyCode::Home => 0x4A,
        KeyCode::PageUp => 0x4B,
        KeyCode::Delete => 0x4C,
        KeyCode::End => 0x4D,
        KeyCode::PageDown => 0x4E,
        KeyCode::ArrowRight => 0x4F,
        KeyCode::ArrowLeft => 0x50,
        KeyCode::ArrowDown => 0x51,
        KeyCode::ArrowUp => 0x52,
        KeyCode::NumLock => 0x53,
        KeyCode::NumpadDivide => 0x54,
        KeyCode::NumpadMultiply => 0x55,
        KeyCode::NumpadSubtract => 0x56,
        KeyCode::NumpadAdd => 0x57,
        KeyCode::NumpadEnter => 0x58,
        KeyCode::Numpad1 => 0x59,
        KeyCode::Numpad2 => 0x5A,
        KeyCode::Numpad3 => 0x5B,
        KeyCode::Numpad4 => 0x5C,
        KeyCode::Numpad5 => 0x5D,
        KeyCode::Numpad6 => 0x5E,
        KeyCode::Numpad7 => 0x5F,
        KeyCode::Numpad8 => 0x60,
        KeyCode::Numpad9 => 0x61,
        KeyCode::Numpad0 => 0x62,
        KeyCode::NumpadDecimal => 0x63,
        KeyCode::IntlBackslash => 0x64,
        KeyCode::ContextMenu => 0x65,
        KeyCode::Power => 0x66,
        KeyCode::NumpadEqual => 0x67,
        KeyCode::F13 => 0x68,
        KeyCode::F14 => 0x69,
        KeyCode::F15 => 0x6A,
        KeyCode::F16 => 0x6B,
        KeyCode::F17 => 0x6C,
        KeyCode::F18 => 0x6D,
        KeyCode::F19 => 0x6E,
        KeyCode::F20 => 0x6F,
        KeyCode::F21 => 0x70,
        KeyCode::F22 => 0x71,
        KeyCode::F23 => 0x72,
        KeyCode::F24 => 0x73,
        KeyCode::NumpadComma => 0x85,
        KeyCode::IntlRo => 0x87,
        KeyCode::KanaMode => 0x88,
        KeyCode::IntlYen => 0x89,
        KeyCode::Convert => 0x8A,
        KeyCode::NonConvert => 0x8B,
        KeyCode::Lang1 => 0x90,
        KeyCode::Lang2 => 0x91,
        KeyCode::Lang3 => 0x92,
        KeyCode::Lang4 => 0x93,
        KeyCode::Lang5 => 0x94,
        KeyCode::ControlLeft => 0xE0,
        KeyCode::ShiftLeft => 0xE1,
        KeyCode::AltLeft => 0xE2,
        KeyCode::SuperLeft => 0xE3,
        KeyCode::ControlRight => 0xE4,
        KeyCode::ShiftRight => 0xE5,
        KeyCode::AltRight => 0xE6,
        KeyCode::SuperRight => 0xE7,
        _ => return None,
    })
}

#[cfg(feature = "winit")]
/// Reverse mapping: HID usage -> winit KeyCode (best effort).
pub fn winit_keycode_from_hid(hid: u16) -> Option<KeyCode> {
    // A few common ones; full reverse not required.
    match hid {
        0x04 => Some(KeyCode::KeyA),
        0x28 => Some(KeyCode::Enter),
        0x29 => Some(KeyCode::Escape),
        0x2C => Some(KeyCode::Space),
        0xE0 => Some(KeyCode::ControlLeft),
        0xE1 => Some(KeyCode::ShiftLeft),
        _ => None,
    }
}

#[cfg(test)]
mod mac_tests {
    use super::*;

    #[test]
    fn table_is_a_bijection() {
        for &(vk, hid) in MAC_HID {
            assert_eq!(hid_from_mac(vk), Some(hid), "vk {vk:#x}");
            assert_eq!(mac_from_hid(hid), Some(vk), "hid {hid:#x}");
        }
        assert_eq!(hid_from_mac(0x00), Some(0x04));
        assert_eq!(mac_from_hid(0x29), Some(0x35));
        assert_eq!(hid_from_mac(0x3F), None);
    }
}
