//! Windows input injection through `SendInput`.
//!
//! Keys are sent as scan codes (physical positions), so games that read
//! DirectInput see them and the host's keyboard layout applies.
//! `SendInput` cannot reach elevated windows unless the host is elevated too.

/// `(set 1 scan code, extended)` for a USB HID keyboard usage.
pub fn scan_from_hid(hid: u16) -> Option<(u16, bool)> {
    // Usages 0x04..=0x1D are the letters A..Z.
    const LETTERS: [u16; 26] = [
        0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18,
        0x19, 0x10, 0x13, 0x1F, 0x14, 0x16, 0x2F, 0x11, 0x2D, 0x15, 0x2C,
    ];
    let plain = |code: u16| Some((code, false));
    let extended = |code: u16| Some((code, true));
    match hid {
        0x04..=0x1D => plain(LETTERS[usize::from(hid - 0x04)]),
        // 1..9 and 0.
        0x1E..=0x27 => plain(hid - 0x1E + 0x02),
        0x28 => plain(0x1C),
        0x29 => plain(0x01),
        0x2A => plain(0x0E),
        0x2B => plain(0x0F),
        0x2C => plain(0x39),
        0x2D => plain(0x0C),
        0x2E => plain(0x0D),
        0x2F => plain(0x1A),
        0x30 => plain(0x1B),
        0x31 => plain(0x2B),
        0x33 => plain(0x27),
        0x34 => plain(0x28),
        0x35 => plain(0x29),
        0x36 => plain(0x33),
        0x37 => plain(0x34),
        0x38 => plain(0x35),
        0x39 => plain(0x3A),
        // F1..F10, then F11 and F12.
        0x3A..=0x43 => plain(hid - 0x3A + 0x3B),
        0x44 => plain(0x57),
        0x45 => plain(0x58),
        0x49 => extended(0x52),
        0x4A => extended(0x47),
        0x4B => extended(0x49),
        0x4C => extended(0x53),
        0x4D => extended(0x4F),
        0x4E => extended(0x51),
        0x4F => extended(0x4D),
        0x50 => extended(0x4B),
        0x51 => extended(0x50),
        0x52 => extended(0x48),
        // Keypad.
        0x53 => extended(0x45),
        0x54 => extended(0x35),
        0x55 => plain(0x37),
        0x56 => plain(0x4A),
        0x57 => plain(0x4E),
        0x58 => extended(0x1C),
        0x59 => plain(0x4F),
        0x5A => plain(0x50),
        0x5B => plain(0x51),
        0x5C => plain(0x4B),
        0x5D => plain(0x4C),
        0x5E => plain(0x4D),
        0x5F => plain(0x47),
        0x60 => plain(0x48),
        0x61 => plain(0x49),
        0x62 => plain(0x52),
        0x63 => plain(0x53),
        0x64 => plain(0x56),
        0x65 => extended(0x5D),
        0xE0 => plain(0x1D),
        0xE1 => plain(0x2A),
        0xE2 => plain(0x38),
        0xE3 => extended(0x5B),
        0xE4 => extended(0x1D),
        0xE5 => plain(0x36),
        0xE6 => extended(0x38),
        0xE7 => extended(0x5C),
        _ => None,
    }
}

#[cfg(target_os = "windows")]
pub use imp::WindowsInjector;

#[cfg(target_os = "windows")]
mod imp {
    use sr_core::{Error, InputEvent, InputInjector, MouseButton, Result};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

    use super::scan_from_hid;

    /// Injects input into the interactive desktop. Releases everything still
    /// held on drop.
    #[derive(Debug, Default)]
    pub struct WindowsInjector {
        keys: Vec<(u16, bool)>,
        /// Bit per wire button value.
        buttons: u8,
        pads: crate::vpad::VirtualPads,
    }

    fn send(input: INPUT) -> Result<()> {
        // SAFETY: one fully initialised INPUT and its size.
        let sent = unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) };
        if sent == 1 {
            Ok(())
        } else {
            Err(Error::permission_denied(
                "SendInput was blocked (elevated window or locked desktop)",
            ))
        }
    }

    fn mouse(flags: u32, dx: i32, dy: i32, data: i32) -> Result<()> {
        send(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: data as u32,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        })
    }

    fn keyboard(scan: u16, flags: u32) -> Result<()> {
        send(INPUT {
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
        })
    }

    fn key(scan: u16, extended: bool, down: bool) -> Result<()> {
        let mut flags = KEYEVENTF_SCANCODE;
        if extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if !down {
            flags |= KEYEVENTF_KEYUP;
        }
        keyboard(scan, flags)
    }

    fn button(index: u8, down: bool) -> Result<()> {
        let (flag_down, flag_up, data) = match index {
            0 => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
            1 => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
            2 => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
            // XBUTTON1 and XBUTTON2.
            3 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 1),
            4 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 2),
            _ => return Err(Error::unsupported("mouse button")),
        };
        mouse(if down { flag_down } else { flag_up }, 0, 0, data)
    }

    impl InputInjector for WindowsInjector {
        fn inject(&mut self, event: &InputEvent) -> Result<()> {
            match event {
                // Without MOUSEEVENTF_VIRTUALDESK, 0..=65535 spans the primary
                // display, which is exactly the protocol's range.
                InputEvent::MouseMoveAbs { x, y } => mouse(
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE,
                    i32::from(*x),
                    i32::from(*y),
                    0,
                ),
                InputEvent::MouseMoveRel { dx, dy } => {
                    mouse(MOUSEEVENTF_MOVE, i32::from(*dx), i32::from(*dy), 0)
                }
                InputEvent::MouseButton { btn, down } => {
                    let index = MouseButton::to_u8(btn);
                    button(index, *down)?;
                    if *down {
                        self.buttons |= 1 << index;
                    } else {
                        self.buttons &= !(1 << index);
                    }
                    Ok(())
                }
                // Protocol units are Windows wheel units (120 per notch).
                InputEvent::Scroll { dx, dy } => {
                    if *dy != 0 {
                        mouse(MOUSEEVENTF_WHEEL, 0, 0, i32::from(*dy))?;
                    }
                    if *dx != 0 {
                        mouse(MOUSEEVENTF_HWHEEL, 0, 0, i32::from(*dx))?;
                    }
                    Ok(())
                }
                InputEvent::Key { hid_usage, down } => {
                    let (scan, ext) = scan_from_hid(*hid_usage).ok_or_else(|| {
                        Error::invalid_argument(crate::at::unmapped_hid(*hid_usage))
                    })?;
                    key(scan, ext, *down)?;
                    self.keys.retain(|&k| k != (scan, ext));
                    if *down {
                        self.keys.push((scan, ext));
                    }
                    Ok(())
                }
                InputEvent::Text(text) => {
                    for unit in text.encode_utf16() {
                        keyboard(unit, KEYEVENTF_UNICODE)?;
                        keyboard(unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP)?;
                    }
                    Ok(())
                }
                InputEvent::Gamepad { id, state } => self.pads.update(*id, state),
                InputEvent::Touch { .. } => Err(Error::unsupported("touch input")),
            }
        }
    }

    impl Drop for WindowsInjector {
        fn drop(&mut self) {
            for (scan, ext) in self.keys.drain(..) {
                let _ = key(scan, ext, false);
            }
            for index in 0..5 {
                if self.buttons & (1 << index) != 0 {
                    let _ = button(index, false);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::scan_from_hid;

    #[test]
    fn every_key_the_mac_client_can_send_has_a_scan_code() {
        let mut missing = Vec::new();
        for vk in 0u16..128 {
            let Some(hid) = crate::keymap::hid_from_mac(vk) else {
                continue;
            };
            // Mac-only media keys, F13+ and keypad "=" have no mapping.
            let mac_only = matches!(hid, 0x67..=0x6F | 0x7F..=0x81);
            if scan_from_hid(hid).is_none() && !mac_only {
                missing.push(hid);
            }
        }
        assert!(missing.is_empty(), "unmapped: {missing:#x?}");
    }

    #[test]
    fn scan_codes_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for hid in 0u16..=0xFF {
            if let Some(code) = scan_from_hid(hid) {
                assert!(seen.insert(code), "duplicate {code:?} for {hid:#x}");
            }
        }
        assert_eq!(scan_from_hid(0x04), Some((0x1E, false)));
        assert_eq!(scan_from_hid(0x52), Some((0x48, true)));
    }
}
