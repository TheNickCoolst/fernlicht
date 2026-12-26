//! AMF (Advanced Media Framework) backend scaffold for `sr-codec-windows`.
//!
//! Full AMF integration is deferred ("AMF backend (later)"). What is here is a
//! safe availability probe and the pure helpers needed to select AMF as a
//! fallback backend, mirroring the NVENC helpers so the selection logic is
//! testable on the dev machine.

/// AMF DLL name probed on Windows.
pub const AMF_DLL: &str = "amfrt64.dll";

/// Probe AMF availability. Safe on every OS: returns false off-Windows.
pub fn probe_amf() -> bool {
    #[cfg(target_os = "windows")]
    {
        use libloading::Library;
        // SAFETY: loading a well-known system DLL by name; failure means
        // "unavailable", never panics.
        unsafe { Library::new(AMF_DLL) }.is_ok()
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// Map a SuperRemote codec to an AMF codec index, or None if unsupported.
pub const fn codec_to_amf(c: sr_core::Codec) -> Option<u32> {
    match c {
        sr_core::Codec::H264 => Some(0),
        sr_core::Codec::Hevc => Some(1),
        sr_core::Codec::Av1 => Some(2),
    }
}

/// Choose the best backend name including AMF fallback.
pub const fn select_backend_with_amf(
    nvenc_available: bool,
    mf_count: u32,
    amf_available: bool,
) -> &'static str {
    if nvenc_available {
        "nvenc"
    } else if mf_count > 0 {
        "media-foundation"
    } else if amf_available {
        "amf"
    } else {
        "none"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_amf_safe() {
        let _ = probe_amf();
    }

    #[test]
    fn codec_to_amf_all() {
        assert!(codec_to_amf(sr_core::Codec::H264).is_some());
        assert!(codec_to_amf(sr_core::Codec::Hevc).is_some());
        assert!(codec_to_amf(sr_core::Codec::Av1).is_some());
    }

    #[test]
    fn select_backend_with_amf_prefers_mf_over_amf() {
        assert_eq!(select_backend_with_amf(false, 2, true), "media-foundation");
        assert_eq!(select_backend_with_amf(false, 0, true), "amf");
        assert_eq!(select_backend_with_amf(false, 0, false), "none");
        assert_eq!(select_backend_with_amf(true, 0, true), "nvenc");
    }
}
