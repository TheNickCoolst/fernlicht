//! Hardware keyboard codes of Linux and Android to USB HID usages.

/// USB HID keyboard usage of a Linux key code (`KEY_*`), which Android calls
/// the scan code. It names the position of the key, not its label.
pub fn hid_from_linux(code: u16) -> Option<u16> {
    /// `KEY_*` codes 0 to 111.
    const TABLE: [u8; 112] = [
        0x00, 0x29, 0x1E, 0x1F, 0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x2D, 0x2E, 0x2A,
        0x2B, // Q to P, brackets, enter
        0x14, 0x1A, 0x08, 0x15, 0x17, 0x1C, 0x18, 0x0C, 0x12, 0x13, 0x2F, 0x30, 0x28,
        0xE0, // A to L, semicolon, apostrophe, grave
        0x04, 0x16, 0x07, 0x09, 0x0A, 0x0B, 0x0D, 0x0E, 0x0F, 0x33, 0x34, 0x35, 0xE1,
        0x31, // Z to M, comma, dot, slash
        0x1D, 0x1B, 0x06, 0x19, 0x05, 0x11, 0x10, 0x36, 0x37, 0x38, 0xE5, 0x55, 0xE2, 0x2C,
        0x39, // F1 to F10
        0x3A, 0x3B, 0x3C, 0x3D, 0x3E, 0x3F, 0x40, 0x41, 0x42, 0x43, 0x53, 0x47, // keypad
        0x5F, 0x60, 0x61, 0x56, 0x5C, 0x5D, 0x5E, 0x57, 0x59, 0x5A, 0x5B, 0x62, 0x63, 0x00, 0x00,
        0x64, 0x44, 0x45, // 89 to 95: Japanese keys
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x58, 0xE4, 0x54, 0x46, 0xE6, 0x00, 0x4A, 0x52,
        0x4B, 0x50, 0x4F, 0x4D, 0x51, 0x4E, 0x49, 0x4C,
    ];
    let hid = match code {
        119 => 0x48,
        125 => 0xE3,
        126 => 0xE7,
        127 => 0x65,
        _ => u16::from(*TABLE.get(usize::from(code))?),
    };
    (hid != 0).then_some(hid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_keys_and_no_duplicates() {
        // KEY_* from linux/input-event-codes.h.
        let known = [
            (1, 0x29),   // esc
            (2, 0x1E),   // 1
            (11, 0x27),  // 0
            (14, 0x2A),  // backspace
            (16, 0x14),  // q
            (25, 0x13),  // p
            (28, 0x28),  // enter
            (29, 0xE0),  // left ctrl
            (30, 0x04),  // a
            (38, 0x0F),  // l
            (42, 0xE1),  // left shift
            (44, 0x1D),  // z
            (50, 0x10),  // m
            (54, 0xE5),  // right shift
            (56, 0xE2),  // left alt
            (57, 0x2C),  // space
            (59, 0x3A),  // f1
            (68, 0x43),  // f10
            (71, 0x5F),  // keypad 7
            (74, 0x56),  // keypad minus
            (82, 0x62),  // keypad 0
            (86, 0x64),  // the key next to left shift
            (87, 0x44),  // f11
            (88, 0x45),  // f12
            (96, 0x58),  // keypad enter
            (97, 0xE4),  // right ctrl
            (100, 0xE6), // right alt
            (102, 0x4A), // home
            (103, 0x52), // up
            (105, 0x50), // left
            (106, 0x4F), // right
            (108, 0x51), // down
            (111, 0x4C), // delete
            (125, 0xE3), // left meta
        ];
        for (code, hid) in known {
            assert_eq!(hid_from_linux(code), Some(hid), "{code}");
        }
        let mut seen = std::collections::HashSet::new();
        for code in 0..1000 {
            if let Some(hid) = hid_from_linux(code) {
                assert!(seen.insert(hid), "{code} repeats {hid:#x}");
            }
        }
        assert_eq!(hid_from_linux(0), None);
    }
}
