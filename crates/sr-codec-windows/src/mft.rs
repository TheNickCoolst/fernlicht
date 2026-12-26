//! Media Foundation per-frame I/O helpers for `sr-codec-windows`.
//!
//! The actual `IMFTransform::ProcessInput`/`ProcessOutput` calls require a
//! hardware MFT and a D3D device manager; they are driven on Windows only.
//! What lives here is the bookkeeping that is testable on the dev machine:
//! PTS/duration conversion, sample metadata, and the D3D device-manager
//! factory (Windows-gated, compile-checked via the cross-target).

#[cfg(target_os = "windows")]
use sr_core::{Error, Result};

/// Metadata describing one input sample handed to an MFT.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MftSampleMeta {
    /// Presentation time in 100-ns units (Media Foundation timebase).
    pub pts_100ns: i64,
    /// Duration in 100-ns units.
    pub duration_100ns: i64,
    /// True when this sample must be encoded as a keyframe.
    pub keyframe: bool,
}

impl MftSampleMeta {
    /// Build from a PTS in microseconds and a frame duration in microseconds.
    pub fn from_us(pts_us: u64, duration_us: u64, keyframe: bool) -> Self {
        MftSampleMeta {
            pts_100ns: (pts_us as i64).saturating_mul(10),
            duration_100ns: (duration_us as i64).saturating_mul(10),
            keyframe,
        }
    }
}

/// State tracked by the MFT I/O path (input/output sample counts).
#[derive(Debug, Clone, Copy, Default)]
pub struct MftIoState {
    pub input_samples: u64,
    pub output_samples: u64,
    pub dropped: u64,
}

impl MftIoState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record one input sample.
    pub fn record_input(&mut self) {
        self.input_samples = self.input_samples.saturating_add(1);
    }

    /// Record one output sample.
    pub fn record_output(&mut self) {
        self.output_samples = self.output_samples.saturating_add(1);
    }

    /// Record a dropped sample (encoder absorbed input without output).
    pub fn record_drop(&mut self) {
        self.dropped = self.dropped.saturating_add(1);
    }

    /// True when input and output counts are balanced (low-latency 1:1).
    pub fn is_balanced(&self) -> bool {
        self.output_samples + self.dropped >= self.input_samples
    }
}

/// CodecAPI property name constants used for low-latency tuning.
pub mod codecapi {
    /// AVLowLatencyMode (VT / MF): enable low-latency encode.
    pub const AV_LOW_LATENCY_MODE: &str = "AVLowLatencyMode";
    /// Request a forced keyframe on the next frame.
    pub const FORCE_KEYFRAME: &str = "ForceKeyFrame";
    /// Target bitrate in bits/sec (adaptive).
    pub const ENCODER_BITRATE: &str = "EncoderBitrate";
}

/// Create a D3D11 device manager for an MFT. Windows-only.
#[cfg(target_os = "windows")]
pub fn create_device_manager(
    device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
) -> Result<windows::Win32::Media::MediaFoundation::IMFDXGIDeviceManager> {
    use windows::Win32::Media::MediaFoundation::MFCreateDXGIDeviceManager;
    // SAFETY: MFCreateDXGIDeviceManager writes a token and a manager into
    // valid stack slots; device is a valid COM object from d3d::create_device
    // or an externally supplied capturer device.
    let mut token: u32 = 0;
    let mut manager: Option<windows::Win32::Media::MediaFoundation::IMFDXGIDeviceManager> = None;
    unsafe { MFCreateDXGIDeviceManager(&mut token, &mut manager) }
        .map_err(|e| Error::platform(e.to_string()))?;
    let manager = manager.ok_or_else(|| Error::platform("no dxgi device manager"))?;
    // SAFETY: ResetDevice hands the device to the manager; token identifies
    // the session.
    unsafe { manager.ResetDevice(device, token) }.map_err(|e| Error::platform(e.to_string()))?;
    let _ = token;
    Ok(manager)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_meta_from_us() {
        let m = MftSampleMeta::from_us(1_000_000, 16_667, true);
        assert_eq!(m.pts_100ns, 10_000_000);
        assert_eq!(m.duration_100ns, 166_670);
        assert!(m.keyframe);
    }

    #[test]
    fn sample_meta_zero() {
        let m = MftSampleMeta::from_us(0, 0, false);
        assert_eq!(m.pts_100ns, 0);
        assert_eq!(m.duration_100ns, 0);
        assert!(!m.keyframe);
    }

    #[test]
    fn io_state_balanced() {
        let mut s = MftIoState::new();
        s.record_input();
        s.record_input();
        s.record_output();
        s.record_output();
        assert!(s.is_balanced());
        s.record_input();
        assert!(!s.is_balanced());
        s.record_drop();
        assert!(s.is_balanced());
    }

    #[test]
    fn io_state_saturates() {
        let mut s = MftIoState {
            input_samples: u64::MAX,
            ..Default::default()
        };
        s.record_input();
        assert_eq!(s.input_samples, u64::MAX);
    }

    #[test]
    fn codecapi_constants_nonempty() {
        assert!(!codecapi::AV_LOW_LATENCY_MODE.is_empty());
        assert!(!codecapi::FORCE_KEYFRAME.is_empty());
        assert!(!codecapi::ENCODER_BITRATE.is_empty());
    }
}
