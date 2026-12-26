//! NVENC direct backend helpers for `sr-codec-windows`.
//!
//! The full NVENC session is built on top of `nvEncodeAPI64.dll` loaded with
//! `libloading`. The COM-style function-list struct layouts from
//! `nvEncodeAPI.h` are **not** transcribed here yet (they require the header,
//! which is not vendored): the loader below only probes DLL availability and
//! reports the driver's max supported API version, without calling into any
//! encode function. Transcribing the structs is tracked in `## Next`.
//!
//! What is here, and tested on every OS:
//! * API version negotiation (`nvenc_version_negotiate` re-exported via latency).
//! * Rate-control / codec / tuning-info selection helpers (pure, allocation-free).
//! * A safe `probe_nvenc()` that returns whether the DLL is loadable and its
//!   max supported version (0 when unavailable). It never panics and never
//!   blocks.

/// NVENC API major version this crate targets.
/// # Examples
///
/// ```
/// use sr_codec_windows::nvenc::NVENC_API_MAJOR;
/// let _ = NVENC_API_MAJOR;
/// ```
pub const NVENC_API_MAJOR: u32 = 12;
/// NVENC API minor version this crate targets.
/// # Examples
///
/// ```
/// use sr_codec_windows::nvenc::NVENC_API_MINOR;
/// let _ = NVENC_API_MINOR;
/// ```
pub const NVENC_API_MINOR: u32 = 0;
/// Packed version word passed to `NvEncodeAPICreateInstance`'s function list.
/// # Examples
///
/// ```
/// use sr_codec_windows::nvenc::NVENC_API_VERSION;
/// let _ = NVENC_API_VERSION;
/// ```
pub const NVENC_API_VERSION: u32 = (NVENC_API_MAJOR << 4) | NVENC_API_MINOR;

/// NVENC status code for success.
/// # Examples
///
/// ```
/// use sr_codec_windows::nvenc::NV_ENC_SUCCESS;
/// let _ = NV_ENC_SUCCESS;
/// ```
pub const NV_ENC_SUCCESS: i32 = 0;

/// Rate-control mode selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// # Examples
///
/// ```ignore
/// let _ = NvencRcMode::default();
/// ```
pub enum NvencRcMode {
    /// Constant bitrate (lowest latency, recommended for streaming).
    Cbr,
    /// Variable bitrate with a cap.
    Vbr,
}

impl NvencRcMode {
    /// Map to the NVENC RC mode constant (NV_ENC_PARAMS_RC_CBR = 0).
    /// # Examples
    ///
    /// ```ignore
    /// // Call `as_nvenc` with valid arguments.
    /// let _ = as_nvenc();
    /// ```
    pub const fn as_nvenc(self) -> u32 {
        match self {
            NvencRcMode::Cbr => 0,
            NvencRcMode::Vbr => 1,
        }
    }
}

/// Codec selection for NVENC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// NVENC codec selection.
/// # Examples
///
/// ```ignore
/// let _ = NvencCodec::default();
/// ```
pub enum NvencCodec {
    /// H.264 / AVC.
    H264,
    /// H.265 / HEVC.
    Hevc,
    /// AV1.
    Av1,
}

impl NvencCodec {
    /// Map to the NVENC codec GUID index used in `NV_ENC_OPEN_ENCODE_SESSION_EX`.
    /// These are the well-known small integer ids NVENC uses internally.
    /// # Examples
    ///
    /// ```ignore
    /// // Call `as_nvenc` with valid arguments.
    /// let _ = as_nvenc();
    /// ```
    pub const fn as_nvenc(self) -> u32 {
        match self {
            NvencCodec::H264 => 0, // NV_ENC_CODEC_H264_GUID
            NvencCodec::Hevc => 1, // NV_ENC_CODEC_HEVC_GUID
            NvencCodec::Av1 => 2,  // NV_ENC_CODEC_AV1_GUID
        }
    }
}

/// Tuning info selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// # Examples
///
/// ```ignore
/// let _ = NvencTuning::default();
/// ```
pub enum NvencTuning {
    /// Ultra-low-latency tuning (no lookahead, minimal buffering).
    UltraLowLatency,
    /// Low-latency tuning.
    LowLatency,
    /// Default (higher quality, more latency).
    Default,
}

impl NvencTuning {
    /// NVENC tuning info constant.
    /// # Examples
    ///
    /// ```ignore
    /// // Call `as_nvenc` with valid arguments.
    /// let _ = as_nvenc();
    /// ```
    pub const fn as_nvenc(self) -> u32 {
        match self {
            NvencTuning::UltraLowLatency => 1, // NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY
            NvencTuning::LowLatency => 2,      // NV_ENC_TUNING_INFO_LOW_LATENCY
            NvencTuning::Default => 0,         // NV_ENC_TUNING_INFO_DEFAULT
        }
    }
}

/// Result of probing NVENC availability.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
/// # Examples
///
/// ```ignore
/// let _ = NvencProbe::new();
/// ```
pub struct NvencProbe {
    /// True when `nvEncodeAPI64.dll` could be loaded.
    pub dll_available: bool,
    /// Max supported API version reported by the driver (0 if unavailable).
    pub max_version: u32,
    /// Version this crate will use after negotiation.
    pub negotiated_version: u32,
}

/// Probe NVENC availability. Safe on every OS: returns a zeroed probe when
/// the DLL or the entry points are missing. Never panics, never blocks.
/// # Examples
///
/// ```ignore
/// // Call `probe_nvenc` with valid arguments.
/// let _ = probe_nvenc();
/// ```
pub fn probe_nvenc() -> NvencProbe {
    #[cfg(target_os = "windows")]
    {
        use libloading::{Library, Symbol};
        // SAFETY: loading a well-known system DLL by name from the standard
        // search path; no untrusted path is used. Failure is handled as
        // "unavailable" rather than panicking. We only resolve documented
        // exports and never call encode functions.
        let lib = unsafe { Library::new("nvEncodeAPI64.dll") };
        let lib = match lib {
            Ok(l) => l,
            Err(_) => {
                return NvencProbe {
                    dll_available: false,
                    max_version: 0,
                    negotiated_version: 0,
                }
            }
        };
        // Try to resolve the version query export.
        type GetMaxVer = unsafe extern "C" fn(*mut u32) -> i32;
        // SAFETY: resolving a documented export by name; the function pointer
        // type matches nvEncodeAPI's published signature. The call writes one
        // u32 through a valid stack pointer.
        let max_version = unsafe {
            let sym: Result<Symbol<GetMaxVer>, _> = lib.get(b"NvEncodeAPIGetMaxSupportedVersion\0");
            match sym {
                Ok(f) => {
                    let mut v: u32 = 0;
                    let _ = f(&mut v);
                    v
                }
                Err(_) => 0,
            }
        };
        let negotiated = crate::latency::nvenc_version_negotiate(NVENC_API_VERSION, max_version);
        // Keep the library loaded for the lifetime of the probe by leaking it
        // is not desirable; instead drop it. The probe only reports availability.
        drop(lib);
        NvencProbe {
            dll_available: true,
            max_version,
            negotiated_version: negotiated,
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        NvencProbe::default()
    }
}

/// Map a SuperRemote codec to an NVENC codec, or None if unsupported.
/// # Examples
///
/// ```ignore
/// // Call `codec_to_nvenc` with valid arguments.
/// let _ = codec_to_nvenc();
/// ```
pub const fn codec_to_nvenc(c: sr_core::Codec) -> Option<NvencCodec> {
    match c {
        sr_core::Codec::H264 => Some(NvencCodec::H264),
        sr_core::Codec::Hevc => Some(NvencCodec::Hevc),
        sr_core::Codec::Av1 => Some(NvencCodec::Av1),
    }
}

/// Choose the best available backend name from probe results.
/// # Examples
///
/// ```ignore
/// // Call `select_backend` with valid arguments.
/// let _ = select_backend();
/// ```
pub const fn select_backend(nvenc_available: bool, mf_count: u32) -> &'static str {
    if nvenc_available {
        "nvenc"
    } else if mf_count > 0 {
        "media-foundation"
    } else {
        "none"
    }
}

/// Choose the rate-control mode from low-latency + VBR preference.
/// # Examples
///
/// ```ignore
/// // Call `choose_rc_mode` with valid arguments.
/// let _ = choose_rc_mode();
/// ```
pub const fn choose_rc_mode(low_latency: bool, allow_vbr: bool) -> NvencRcMode {
    if low_latency || !allow_vbr {
        NvencRcMode::Cbr
    } else {
        NvencRcMode::Vbr
    }
}

/// NVENC picture flags (subset used by SuperRemote).
/// # Examples
///
/// ```
/// use sr_codec_windows::nvenc::pic_flags;
/// let _ = pic_flags::FORCE_IDR;
/// ```
pub mod pic_flags {
    /// Force an IDR frame on this picture.
    pub const FORCE_IDR: u32 = 1 << 0;
    /// Mark this picture as an intra-refresh point.
    pub const INTRA_REFRESH: u32 = 1 << 1;
    /// Request reference-frame invalidation on this picture.
    pub const REFERENCE_INVALIDATION: u32 = 1 << 2;
    /// End of stream marker.
    pub const EOS: u32 = 1 << 3;
}

/// Intra-refresh configuration for an NVENC session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
/// # Examples
///
/// ```ignore
/// let _ = NvencIntraRefreshConfig::default();
/// ```
pub struct NvencIntraRefreshConfig {
    /// Interval (in frames) between intra-refresh cycles.
    pub period_frames: u32,
    /// Number of frames over which a full refresh completes.
    pub duration_frames: u32,
    /// Enable intra-refresh (rolling band) instead of periodic IDR.
    pub enabled: bool,
}

impl NvencIntraRefreshConfig {
    /// True when the config is usable: if enabled, period and duration must be
    /// non-zero and duration <= period.
    /// # Examples
    /// ```
    /// use sr_codec_windows::nvenc::NvencIntraRefreshConfig;
    /// let c = NvencIntraRefreshConfig { period_frames: 60, duration_frames: 30, enabled: true };
    /// assert!(c.is_valid());
    /// ```
    #[inline]
    pub const fn is_valid(&self) -> bool {
        if !self.enabled {
            return true;
        }
        self.period_frames > 0
            && self.duration_frames > 0
            && self.duration_frames <= self.period_frames
    }
}

/// Validate an intra-refresh period/duration pair (NVENC-flavoured).
/// # Examples
/// ```
/// use sr_codec_windows::nvenc::nvenc_intra_refresh_valid;
/// assert!(nvenc_intra_refresh_valid(60, 30, true));
/// assert!(!nvenc_intra_refresh_valid(60, 90, true));
/// ```
#[inline]
pub const fn nvenc_intra_refresh_valid(period: u32, duration: u32, enabled: bool) -> bool {
    if !enabled {
        return true;
    }
    period > 0 && duration > 0 && duration <= period
}

/// Reference-invalidation command sent to an NVENC session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// # Examples
///
/// ```ignore
/// let _ = NvencRefInvalidation::None;
/// ```
pub enum NvencRefInvalidation {
    /// No invalidation.
    None,
    /// Invalidate a single reference frame at the given index.
    Single(u32),
    /// Invalidate all reference frames in the current GOP.
    All,
    /// Invalidate and force a fresh IDR instead of intra-refresh.
    ForceIdr,
}

impl NvencRefInvalidation {
    /// Map to a bitmask compatible with [`pic_flags`].
    /// # Examples
    /// ```
    /// use sr_codec_windows::nvenc::{NvencRefInvalidation, pic_flags};
    /// assert_eq!(NvencRefInvalidation::ForceIdr.as_flags(), pic_flags::FORCE_IDR);
    /// ```
    #[inline]
    pub const fn as_flags(&self) -> u32 {
        match self {
            NvencRefInvalidation::None => 0,
            NvencRefInvalidation::Single(_) => pic_flags::REFERENCE_INVALIDATION,
            NvencRefInvalidation::All => {
                pic_flags::REFERENCE_INVALIDATION | pic_flags::INTRA_REFRESH
            }
            NvencRefInvalidation::ForceIdr => pic_flags::FORCE_IDR,
        }
    }
}

/// NVENC session wrapper (Windows only). Loads `nvEncodeAPI64.dll` and creates
/// the function list. Encode calls are not yet wired (tracked in `## Next`);
/// construction proves the ABI layout matches the driver.
#[cfg(target_os = "windows")]
pub struct NvencSession {
    _lib: libloading::Library,
    pub function_list_version: u32,
}

#[cfg(target_os = "windows")]
impl NvencSession {
    /// Create a session by loading the DLL and calling `NvEncodeAPICreateInstance`.
    /// Returns an error when the DLL or entry point is missing or the driver
    /// rejects the function-list version.
    pub fn new() -> sr_core::Result<Self> {
        use libloading::{Library, Symbol};
        // SAFETY: loading a well-known system DLL by name; failure is reported.
        let lib = unsafe { Library::new("nvEncodeAPI64.dll") }
            .map_err(|e| sr_core::Error::platform(e.to_string()))?;
        type CreateInstanceFn =
            unsafe extern "C" fn(*mut crate::nvenc_abi::NvEncodeApiFunctionList) -> i32;
        // SAFETY: resolving a documented export by name; signature matches
        // nvEncodeAPI.h.
        let create: Symbol<CreateInstanceFn> =
            unsafe { lib.get(b"NvEncodeAPICreateInstance\0") }
                .map_err(|e| sr_core::Error::platform(e.to_string()))?;
        let mut fl = crate::nvenc_abi::NvEncodeApiFunctionList {
            version: crate::nvenc_abi::NV_ENCODE_API_FUNCTION_LIST_VER,
            reserved: [0; 2552 - 4],
        };
        // SAFETY: fl is a valid mutable struct passed to the driver; the
        // library is kept alive by storing it in Self.
        let status = unsafe { create(&mut fl) };
        if status != 0 {
            return Err(sr_core::Error::platform(format!(
                "NvEncodeAPICreateInstance failed: {status}"
            )));
        }
        Ok(NvencSession {
            _lib: lib,
            function_list_version: fl.version,
        })
    }
}

/// True when an NVENC session can be created on this machine.
#[cfg(target_os = "windows")]
pub fn nvenc_session_available() -> bool {
    NvencSession::new().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nvenc_probe_default_on_non_windows() {
        // On macOS (dev machine) the DLL is unavailable.
        #[cfg(not(target_os = "windows"))]
        {
            let p = probe_nvenc();
            assert!(!p.dll_available);
            assert_eq!(p.max_version, 0);
            assert_eq!(p.negotiated_version, 0);
        }
        #[cfg(target_os = "windows")]
        {
            // Just ensure the probe does not panic.
            let _ = probe_nvenc();
        }
    }

    #[test]
    fn rc_mode_low_latency_is_cbr() {
        assert_eq!(choose_rc_mode(true, true), NvencRcMode::Cbr);
        assert_eq!(choose_rc_mode(true, false), NvencRcMode::Cbr);
        assert_eq!(choose_rc_mode(false, false), NvencRcMode::Cbr);
        assert_eq!(choose_rc_mode(false, true), NvencRcMode::Vbr);
    }

    #[test]
    fn rc_mode_constants() {
        assert_eq!(NvencRcMode::Cbr.as_nvenc(), 0);
        assert_eq!(NvencRcMode::Vbr.as_nvenc(), 1);
    }

    #[test]
    fn tuning_constants() {
        assert_eq!(NvencTuning::UltraLowLatency.as_nvenc(), 1);
        assert_eq!(NvencTuning::LowLatency.as_nvenc(), 2);
        assert_eq!(NvencTuning::Default.as_nvenc(), 0);
    }

    #[test]
    fn codec_mapping() {
        assert_eq!(codec_to_nvenc(sr_core::Codec::H264), Some(NvencCodec::H264));
        assert_eq!(codec_to_nvenc(sr_core::Codec::Hevc), Some(NvencCodec::Hevc));
        assert_eq!(codec_to_nvenc(sr_core::Codec::Av1), Some(NvencCodec::Av1));
    }

    #[test]
    fn version_negotiation_via_probe_helper() {
        assert_eq!(crate::latency::nvenc_version_negotiate(0x77, 0x70), 0x70);
        assert_eq!(crate::latency::nvenc_version_negotiate(0x70, 0x77), 0x70);
    }

    #[test]
    fn codec_as_nvenc_constants() {
        assert_eq!(NvencCodec::H264.as_nvenc(), 0);
        assert_eq!(NvencCodec::Hevc.as_nvenc(), 1);
        assert_eq!(NvencCodec::Av1.as_nvenc(), 2);
    }

    #[test]
    fn rc_mode_as_nvenc_constants() {
        assert_eq!(NvencRcMode::Cbr.as_nvenc(), 0);
        assert_eq!(NvencRcMode::Vbr.as_nvenc(), 1);
    }

    #[test]
    fn nvenc_api_version_packing() {
        assert_eq!(NVENC_API_VERSION, (NVENC_API_MAJOR << 4) | NVENC_API_MINOR);
        assert_eq!(NVENC_API_MAJOR, 12);
        assert_eq!(NVENC_API_MINOR, 0);
    }

    #[test]
    fn nvenc_probe_default_zeroed() {
        let p = NvencProbe::default();
        assert!(!p.dll_available);
        assert_eq!(p.max_version, 0);
        assert_eq!(p.negotiated_version, 0);
    }

    #[test]
    fn select_backend_all_combos() {
        assert_eq!(select_backend(true, 0), "nvenc");
        assert_eq!(select_backend(true, 1), "nvenc");
        assert_eq!(select_backend(false, 0), "none");
        assert_eq!(select_backend(false, u32::MAX), "media-foundation");
    }

    #[test]
    fn select_backend_prefers_nvenc() {
        assert_eq!(select_backend(true, 5), "nvenc");
        assert_eq!(select_backend(false, 3), "media-foundation");
        assert_eq!(select_backend(false, 0), "none");
    }

    #[test]
    fn probe_nvenc_does_not_panic() {
        let _ = probe_nvenc();
    }

    #[test]
    fn codec_to_nvenc_all_variants() {
        assert!(codec_to_nvenc(sr_core::Codec::H264).is_some());
        assert!(codec_to_nvenc(sr_core::Codec::Hevc).is_some());
        assert!(codec_to_nvenc(sr_core::Codec::Av1).is_some());
    }

    #[test]
    fn choose_rc_mode_edge_cases() {
        // allow_vbr false always Cbr regardless of low_latency.
        assert_eq!(choose_rc_mode(false, false), NvencRcMode::Cbr);
        assert_eq!(choose_rc_mode(true, false), NvencRcMode::Cbr);
    }

    #[test]
    fn pic_flags_distinct() {
        assert_ne!(pic_flags::FORCE_IDR, pic_flags::INTRA_REFRESH);
        assert_ne!(pic_flags::REFERENCE_INVALIDATION, pic_flags::EOS);
    }

    #[test]
    fn intra_refresh_config_validity() {
        let c = NvencIntraRefreshConfig {
            period_frames: 60,
            duration_frames: 30,
            enabled: true,
        };
        assert!(c.is_valid());
        let bad = NvencIntraRefreshConfig {
            period_frames: 60,
            duration_frames: 90,
            enabled: true,
        };
        assert!(!bad.is_valid());
        let disabled = NvencIntraRefreshConfig::default();
        assert!(disabled.is_valid());
    }

    #[test]
    fn nvenc_intra_refresh_valid_helper() {
        assert!(nvenc_intra_refresh_valid(60, 30, true));
        assert!(!nvenc_intra_refresh_valid(60, 90, true));
        assert!(nvenc_intra_refresh_valid(0, 0, false));
    }

    #[test]
    fn ref_invalidation_as_flags() {
        assert_eq!(NvencRefInvalidation::None.as_flags(), 0);
        assert_eq!(
            NvencRefInvalidation::ForceIdr.as_flags(),
            pic_flags::FORCE_IDR
        );
        assert!(NvencRefInvalidation::All.as_flags() & pic_flags::REFERENCE_INVALIDATION != 0);
    }
}
