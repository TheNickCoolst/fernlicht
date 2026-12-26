//! Small shared helpers to avoid `format!`-based `Error::InvalidArgument`
//! strings on the hot injection paths.

/// A reusable description for an unmapped HID usage, compiled once into a
/// `&'static str`.
/// A reusable description for an unmapped HID usage, returned as a `&'static str`
/// so we never format on the injection path.
///
/// `hid` is accepted for consistency with the call sites but ignored here; the
/// message is intentionally generic because the caller already knows the value.
#[inline]
#[must_use]
pub fn unmapped_hid(_hid: u16) -> &'static str {
    "unmapped HID usage"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unmapped_hid_is_static() {
        // These calls exist only to silence the `dead_code` warning; the real
        // use lives in `macos.rs`, `windows.rs` and `linux.rs`.
        let _ = unmapped_hid(0xDEAD);
        let _ = unmapped_hid(0x04);
    }
}
