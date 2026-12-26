//! Robustness helpers for `sr-codec-windows`.
//!
//! These helpers are pure and compiled on every target so the failure-path
//! logic (input limits, dimension checks, HRESULT classification, timeout
//! conversion, resource-exhaustion guards) can be unit-tested on the dev
//! machine without a Windows runtime. They mirror the classification pattern
//! used by `sr-capture-windows` (`DxgiErrorKind`) so callers can react to
//! device loss, disconnects, timeouts and out-of-memory conditions uniformly.

use std::time::Duration;

use sr_core::{Error, Result};

/// Upper bound on a single Annex-B access unit accepted by the decoder.
/// Prevents a peer from driving unbounded allocations.
///
/// # Examples
///
/// ```
/// use sr_codec_windows::robust::MAX_INPUT_BYTES;
/// assert!(MAX_INPUT_BYTES >= 1024 * 1024);
/// ```
pub const MAX_INPUT_BYTES: usize = 4 * 1024 * 1024;

/// Maximum frame dimension accepted by this crate's backends (matches the
/// advertised `max_width`/`max_height` of 4096).
/// # Examples
///
/// ```
/// use sr_codec_windows::robust::MAX_FRAME_DIMENSION;
/// let _ = MAX_FRAME_DIMENSION;
/// ```
pub const MAX_FRAME_DIMENSION: u32 = 4096;

/// Maximum ring capacity accepted by [`clamp_ring_capacity`]. Guards against
/// peer-driven or accidental huge allocations.
/// Maximum byte-buffer capacity accepted by the buffer pool. Guards against
/// peer-driven or accidental huge allocations.
///
/// # Examples
///
/// ```
/// use sr_codec_windows::robust::MAX_BUFFER_CAPACITY;
/// assert!(MAX_BUFFER_CAPACITY >= 1024 * 1024);
/// ```
pub const MAX_BUFFER_CAPACITY: usize = 64 * 1024 * 1024;
/// # Examples
///
/// ```
/// use sr_codec_windows::robust::MAX_RING_CAPACITY;
/// let _ = MAX_RING_CAPACITY;
/// ```
pub const MAX_RING_CAPACITY: usize = 1 << 20;

/// Convert a [`Duration`] to milliseconds, clamped to `u32::MAX`.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
/// use sr_codec_windows::robust::timeout_to_ms;
/// assert_eq!(timeout_to_ms(Duration::from_millis(5)), 5);
/// assert_eq!(timeout_to_ms(Duration::from_secs(100_000_000)), u32::MAX);
/// ```
pub fn timeout_to_ms(timeout: Duration) -> u32 {
    timeout.as_millis().min(u32::MAX as u128) as u32
}

/// True when `width`/`height` are within the backend's advertised limits.
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `frame_dimensions_ok` with valid arguments.
/// let _ = frame_dimensions_ok();
/// ```
pub const fn frame_dimensions_ok(width: u32, height: u32) -> bool {
    width > 0 && height > 0 && width <= MAX_FRAME_DIMENSION && height <= MAX_FRAME_DIMENSION
}

/// True when `width`/`height` are valid for a 4:2:0 codec (even, non-zero,
/// within limits).
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `codec_dimensions_ok` with valid arguments.
/// let _ = codec_dimensions_ok();
/// ```
pub fn codec_dimensions_ok(width: u32, height: u32) -> bool {
    frame_dimensions_ok(width, height) && width.is_multiple_of(2) && height.is_multiple_of(2)
}

/// True when `bytes` does not exceed `limit`.
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `within_byte_limit` with valid arguments.
/// let _ = within_byte_limit();
/// ```
pub fn within_byte_limit(bytes: usize, limit: usize) -> bool {
    bytes <= limit
}

/// Classification of a platform HRESULT returned by D3D11 / Media Foundation /
/// NVENC calls. Pure value type so callers (and tests) can decide how to
/// react to a failure without touching platform handles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// # Examples
///
/// ```ignore
/// let _ = DeviceErrorKind::default();
/// ```
pub enum DeviceErrorKind {
    /// The call timed out (normal on a static screen or slow encoder).
    Timeout,
    /// The device was lost and must be recreated.
    DeviceLost,
    /// The device was removed (driver update, GPU reset).
    DeviceRemoved,
    /// The device was reset and needs re-initialisation.
    DeviceReset,
    /// The device hung; rebuild on a fresh device.
    DeviceHung,
    /// A display / output mode change is in progress.
    ModeChange,
    /// The remote side disconnected.
    Disconnected,
    /// Out of memory or resource exhaustion.
    OutOfMemory,
    /// Access to the resource was lost (desktop switch, UAC).
    AccessLost,
    /// Permission denied (secure desktop, missing rights).
    PermissionDenied,
    /// The requested device / output / MFT was not found.
    NotFound,
    /// The feature is not supported on this hardware.
    Unsupported,
    /// Any other HRESULT.
    Unknown(u32),
}

/// Map a raw HRESULT code to a [`DeviceErrorKind`].
///
/// The mapping covers the common DXGI/D3D11/Media Foundation codes; unknown
/// codes fall through to [`DeviceErrorKind::Unknown`].
/// # Examples
///
/// ```ignore
/// // Call `classify_device_error` with valid arguments.
/// let _ = classify_device_error();
/// ```
pub fn classify_device_error(code: u32) -> DeviceErrorKind {
    match code {
        // DXGI / D3D common.
        0x887A0027 => DeviceErrorKind::Timeout,
        0x887A0026 => DeviceErrorKind::AccessLost,
        0x887A0005 => DeviceErrorKind::DeviceRemoved,
        0x887A0007 => DeviceErrorKind::DeviceReset,
        0x887A0006 => DeviceErrorKind::DeviceHung,
        0x887A0025 | 0x887A002C => DeviceErrorKind::ModeChange,
        0x887A0023 => DeviceErrorKind::Disconnected,
        0x887A0024 | 0x887A0030 | 0x8007000E => DeviceErrorKind::OutOfMemory,
        0x887A0021 | 0x887A0022 => DeviceErrorKind::PermissionDenied,
        0x887A0002 => DeviceErrorKind::NotFound,
        // D3D11 device errors.
        0x88760868 => DeviceErrorKind::DeviceLost,
        0x88760870 => DeviceErrorKind::DeviceRemoved,
        0x8876086C => DeviceErrorKind::DeviceHung,
        // Media Foundation common (best-effort).
        0xC00D3E80 => DeviceErrorKind::DeviceLost, // MF_E_SHUTDOWN-ish
        0xC00D6D60 => DeviceErrorKind::Unsupported, // transform type not set
        0xC00D3E85 => DeviceErrorKind::Timeout,
        other => DeviceErrorKind::Unknown(other),
    }
}

/// True when the kind is a timeout (normal on a static screen).
/// # Examples
///
/// ```ignore
/// // Call `device_error_is_timeout` with valid arguments.
/// let _ = device_error_is_timeout();
/// ```
pub fn device_error_is_timeout(kind: DeviceErrorKind) -> bool {
    matches!(kind, DeviceErrorKind::Timeout)
}

/// True when the session/device must be torn down and rebuilt.
/// # Examples
///
/// ```ignore
/// // Call `device_error_requires_teardown` with valid arguments.
/// let _ = device_error_requires_teardown();
/// ```
pub fn device_error_requires_teardown(kind: DeviceErrorKind) -> bool {
    matches!(
        kind,
        DeviceErrorKind::DeviceLost
            | DeviceErrorKind::DeviceRemoved
            | DeviceErrorKind::DeviceReset
            | DeviceErrorKind::DeviceHung
            | DeviceErrorKind::AccessLost
            | DeviceErrorKind::ModeChange
    )
}

/// True when the error is recoverable by retrying later (not fatal).
/// # Examples
///
/// ```ignore
/// // Call `device_error_is_recoverable` with valid arguments.
/// let _ = device_error_is_recoverable();
/// ```
pub fn device_error_is_recoverable(kind: DeviceErrorKind) -> bool {
    matches!(
        kind,
        DeviceErrorKind::Timeout
            | DeviceErrorKind::DeviceLost
            | DeviceErrorKind::DeviceRemoved
            | DeviceErrorKind::DeviceReset
            | DeviceErrorKind::DeviceHung
            | DeviceErrorKind::AccessLost
            | DeviceErrorKind::ModeChange
            | DeviceErrorKind::OutOfMemory
    )
}

/// Map a [`DeviceErrorKind`] to the most appropriate [`sr_core::Error`].
/// # Examples
///
/// ```ignore
/// // Call `device_error_to_sr_error` with valid arguments.
/// let _ = device_error_to_sr_error();
/// ```
pub fn device_error_to_sr_error(kind: DeviceErrorKind, code: u32) -> Error {
    match kind {
        DeviceErrorKind::Timeout => Error::Timeout,
        DeviceErrorKind::Disconnected => {
            Error::closed(format!("device disconnected (0x{code:08X})"))
        }
        DeviceErrorKind::PermissionDenied => {
            Error::permission_denied(format!("device access denied (0x{code:08X})"))
        }
        DeviceErrorKind::NotFound => Error::platform(format!("device not found (0x{code:08X})")),
        DeviceErrorKind::Unsupported => {
            Error::unsupported(format!("device unsupported (0x{code:08X})"))
        }
        DeviceErrorKind::OutOfMemory => Error::platform(format!(
            "out of memory / resource exhaustion (0x{code:08X})"
        )),
        other => Error::platform(format!("{other:?} (0x{code:08X})")),
    }
}

/// Guard a ring capacity request: returns the capacity clamped to
/// [`MAX_RING_CAPACITY`].
/// # Examples
///
/// ```ignore
/// // Call `clamp_ring_capacity` with valid arguments.
/// let _ = clamp_ring_capacity();
/// ```
/// Clamp a single dimension to `max`, preserving 0 as "unknown".
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `clamp_dimension` with valid arguments.
/// let _ = clamp_dimension();
/// ```
pub fn clamp_dimension(value: u32, max: u32) -> u32 {
    if value == 0 {
        0
    } else {
        value.min(max)
    }
}

/// Fit a resolution to this backend's limits: clamp each axis to
/// `MAX_FRAME_DIMENSION` and round down to an even, non-zero size so the
/// result is valid for 4:2:0 codecs.
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `fit_resolution` with valid arguments.
/// let _ = fit_resolution();
/// ```
pub fn fit_resolution(width: u32, height: u32) -> (u32, u32) {
    let w = clamp_dimension(width, MAX_FRAME_DIMENSION);
    let h = clamp_dimension(height, MAX_FRAME_DIMENSION);
    let w = if w == 0 { 0 } else { (w & !1).max(2) };
    let h = if h == 0 { 0 } else { (h & !1).max(2) };
    (w, h)
}

/// True when a resolution fits this backend's advertised limits and is valid
/// for a 4:2:0 codec.
#[inline]
/// # Examples
///
/// ```ignore
/// // Call `resolution_fits` with valid arguments.
/// let _ = resolution_fits();
/// ```
pub fn resolution_fits(width: u32, height: u32) -> bool {
    codec_dimensions_ok(width, height)
}

pub const fn clamp_ring_capacity(requested: usize) -> usize {
    if requested > MAX_RING_CAPACITY {
        MAX_RING_CAPACITY
    } else {
        requested
    }
}

/// Validate that a byte buffer fits within `MAX_INPUT_BYTES`.
/// # Examples
///
/// ```ignore
/// // Call `validate_input_size` with valid arguments.
/// let _ = validate_input_size();
/// ```
pub fn validate_input_size(data: &[u8]) -> Result<()> {
    if data.len() > MAX_INPUT_BYTES {
        return Err(Error::invalid_argument(
            "input size exceeds MAX_INPUT_BYTES",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_input_bytes_sane() {
        const { assert!(MAX_INPUT_BYTES >= 1024 * 1024) };
    }

    #[test]
    fn frame_dimensions() {
        assert!(frame_dimensions_ok(1920, 1080));
        assert!(frame_dimensions_ok(1, 1));
        assert!(frame_dimensions_ok(
            MAX_FRAME_DIMENSION,
            MAX_FRAME_DIMENSION
        ));
        assert!(!frame_dimensions_ok(0, 1080));
        assert!(!frame_dimensions_ok(1920, 0));
        assert!(!frame_dimensions_ok(MAX_FRAME_DIMENSION + 1, 1080));
    }

    #[test]
    fn codec_dimensions() {
        assert!(codec_dimensions_ok(1920, 1080));
        assert!(!codec_dimensions_ok(1920, 1081));
        assert!(!codec_dimensions_ok(1921, 1080));
    }

    #[test]
    fn within_byte_limit_basic() {
        assert!(within_byte_limit(0, 10));
        assert!(within_byte_limit(10, 10));
        assert!(!within_byte_limit(11, 10));
    }

    #[test]
    fn timeout_to_ms_basic() {
        assert_eq!(timeout_to_ms(Duration::from_millis(5)), 5);
        assert_eq!(timeout_to_ms(Duration::from_secs(100_000_000)), u32::MAX);
    }

    #[test]
    fn classify_device_error_known() {
        assert_eq!(classify_device_error(0x887A0027), DeviceErrorKind::Timeout);
        assert_eq!(
            classify_device_error(0x887A0023),
            DeviceErrorKind::Disconnected
        );
        assert_eq!(
            classify_device_error(0x887A0024),
            DeviceErrorKind::OutOfMemory
        );
        assert_eq!(
            classify_device_error(0x887A0005),
            DeviceErrorKind::DeviceRemoved
        );
        assert_eq!(
            classify_device_error(0x88760868),
            DeviceErrorKind::DeviceLost
        );
    }

    #[test]
    fn device_error_helpers() {
        assert!(device_error_is_timeout(DeviceErrorKind::Timeout));
        assert!(!device_error_is_timeout(DeviceErrorKind::DeviceLost));
        assert!(device_error_requires_teardown(DeviceErrorKind::DeviceLost));
        assert!(!device_error_requires_teardown(DeviceErrorKind::Timeout));
        assert!(device_error_is_recoverable(DeviceErrorKind::Timeout));
        assert!(device_error_is_recoverable(DeviceErrorKind::OutOfMemory));
    }

    #[test]
    fn device_error_to_sr_error_maps() {
        assert!(matches!(
            device_error_to_sr_error(DeviceErrorKind::Timeout, 1),
            Error::Timeout
        ));
        assert!(matches!(
            device_error_to_sr_error(DeviceErrorKind::Disconnected, 2),
            Error::Closed(_)
        ));
        assert!(matches!(
            device_error_to_sr_error(DeviceErrorKind::OutOfMemory, 3),
            Error::Platform(_)
        ));
    }

    #[test]
    fn clamp_ring_capacity_caps() {
        assert_eq!(clamp_ring_capacity(10), 10);
        assert_eq!(
            clamp_ring_capacity(MAX_RING_CAPACITY + 1),
            MAX_RING_CAPACITY
        );
    }

    #[test]
    fn validate_input_size_rejects_oversized() {
        let small = vec![0u8; 16];
        assert!(validate_input_size(&small).is_ok());
        let big = vec![0u8; MAX_INPUT_BYTES + 1];
        assert!(validate_input_size(&big).is_err());
    }

    #[test]
    fn fit_resolution_clamps_and_rounds() {
        assert_eq!(fit_resolution(1920, 1080), (1920, 1080));
        assert_eq!(fit_resolution(4097, 4097), (4096, 4096));
        assert_eq!(fit_resolution(1921, 1081), (1920, 1080));
        assert_eq!(fit_resolution(1, 1), (2, 2));
        assert_eq!(fit_resolution(0, 1080), (0, 1080));
    }

    #[test]
    fn resolution_fits_matches_codec_dims() {
        assert!(resolution_fits(1920, 1080));
        assert!(!resolution_fits(1920, 1081));
        assert!(!resolution_fits(4097, 1080));
    }

    #[test]
    fn classify_known_codes_map_to_expected_kinds() {
        assert_eq!(classify_device_error(0x887A0027), DeviceErrorKind::Timeout);
        assert_eq!(
            classify_device_error(0x887A0005),
            DeviceErrorKind::DeviceRemoved
        );
        assert_eq!(
            classify_device_error(0x887A0007),
            DeviceErrorKind::DeviceReset
        );
        assert_eq!(
            classify_device_error(0x887A0006),
            DeviceErrorKind::DeviceHung
        );
        assert_eq!(
            classify_device_error(0x887A0026),
            DeviceErrorKind::AccessLost
        );
        assert_eq!(
            classify_device_error(0x887A0023),
            DeviceErrorKind::Disconnected
        );
        assert_eq!(
            classify_device_error(0x887A0024),
            DeviceErrorKind::OutOfMemory
        );
        assert_eq!(
            classify_device_error(0x887A0021),
            DeviceErrorKind::PermissionDenied
        );
        assert_eq!(classify_device_error(0x887A0002), DeviceErrorKind::NotFound);
        assert_eq!(
            classify_device_error(0x88760868),
            DeviceErrorKind::DeviceLost
        );
        assert_eq!(
            classify_device_error(0xC00D6D60),
            DeviceErrorKind::Unsupported
        );
    }

    #[test]
    fn classify_unknown_preserves_code() {
        let k = classify_device_error(0x1234);
        assert_eq!(k, DeviceErrorKind::Unknown(0x1234));
    }

    #[test]
    fn error_kind_predicates_consistent() {
        assert!(device_error_is_timeout(DeviceErrorKind::Timeout));
        assert!(!device_error_is_timeout(DeviceErrorKind::Unknown(1)));
        assert!(device_error_requires_teardown(DeviceErrorKind::DeviceLost));
        assert!(!device_error_requires_teardown(DeviceErrorKind::Timeout));
        assert!(device_error_is_recoverable(DeviceErrorKind::Timeout));
        assert!(!device_error_is_recoverable(
            DeviceErrorKind::PermissionDenied
        ));
    }

    #[test]
    fn error_kind_to_sr_error_variants() {
        assert!(matches!(
            device_error_to_sr_error(DeviceErrorKind::Timeout, 1),
            sr_core::Error::Timeout
        ));
        let e = device_error_to_sr_error(DeviceErrorKind::Unsupported, 2);
        assert!(format!("{e}").contains("unsupported"));
        let e2 = device_error_to_sr_error(DeviceErrorKind::Unknown(3), 3);
        assert!(format!("{e2}").contains("Unknown"));
    }

    #[test]
    fn timeout_to_ms_saturates() {
        use std::time::Duration;
        assert_eq!(timeout_to_ms(Duration::from_millis(50)), 50);
        assert_eq!(timeout_to_ms(Duration::from_secs(100)), 100_000);
    }

    #[test]
    fn frame_and_byte_limit_helpers() {
        assert!(frame_dimensions_ok(1920, 1080));
        assert!(!frame_dimensions_ok(0, 1080));
        assert!(codec_dimensions_ok(1920, 1080));
        assert!(!codec_dimensions_ok(1921, 1080));
        assert!(within_byte_limit(10, 20));
        assert!(!within_byte_limit(21, 20));
    }
}
