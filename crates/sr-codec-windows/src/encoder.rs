//! Windows (Media Foundation) video encoder.
//!
//! Real D3D11 device creation and MFT enumeration are wired; the
//! per-frame `ProcessInput`/`ProcessOutput` plumbing is tracked in `## Next`
//! (the MFT I/O path requires a D3D device manager + sample ring that is
//! validated on hardware). Until then `encode` returns a clear error instead
//! of panicking, so the crate stays safe to compile-check on the dev machine.

#![cfg(target_os = "windows")]

use std::thread::ThreadId;

use crate::d3d;
use crate::ltr::LtrState;
use sr_core::{
    CapturedFrame, Codec, ColorInfo, EncodedFrame, EncoderCaps, EncoderConfig, Error, PixelFormat,
    Result, VideoEncoder,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Media::MediaFoundation::*;

/// Windows video encoder (Media Foundation backend).
/// # Examples
///
/// ```ignore
/// let _ = WindowsEncoder::new();
/// ```
pub struct WindowsEncoder {
    /// Boxed so the struct stays small when idle (None) and config data does
    /// not bloat every instance on the stack.
    config: Option<Box<EncoderConfig>>,
    thread_id: Option<ThreadId>,
    device: Option<ID3D11Device>,
    context: Option<ID3D11DeviceContext>,
    /// True when this instance owns `device`/`context` and must release them.
    owns_device: bool,
    /// Number of MFTs found during the last configure (0 = none).
    mfts_found: u32,
    /// Target bitrate stored for adaptive control (no session restart).
    bitrate_kbps: u32,
    fps: u32,
    frame_counter: u64,
    /// Reusable output (Annex-B) buffer, grown to its high-water mark and
    /// reused across frames to avoid per-frame heap allocation.
    output_buf: Vec<u8>,
    /// Color information of the encoded stream (SDR by default; set for HDR).
    color: ColorInfo,
    /// Long-term reference state (reference-frame invalidation).
    ltr: LtrState,
    /// Fixed-capacity ring cursor for encoder input samples (zero per-frame alloc).
    input_ring: crate::ring::RingCursor,
    /// MFT I/O bookkeeping (input/output/drop counts).
    io_state: crate::mft::MftIoState,
}

impl WindowsEncoder {
    /// Create an unconfigured encoder.
    /// # Examples
    ///
    /// ```ignore
    /// // Call `new` with valid arguments.
    /// let _ = new();
    /// ```
    pub fn new() -> Self {
        WindowsEncoder {
            config: None,
            thread_id: None,
            device: None,
            context: None,
            owns_device: true,
            mfts_found: 0,
            bitrate_kbps: 0,
            fps: 0,
            frame_counter: 0,
            output_buf: Vec::new(),
            color: ColorInfo::default(),
            ltr: LtrState::default(),
            input_ring: crate::ring::RingCursor::new(crate::ring::ENCODER_INPUT_RING),
            io_state: crate::mft::MftIoState::new(),
        }
    }

    /// Number of encoder MFTs found at configure time (0 on failure).
    /// # Examples
    ///
    /// ```ignore
    /// // Call `mfts_found` with valid arguments.
    /// let _ = mfts_found();
    /// ```
    pub fn mfts_found(&self) -> u32 {
        self.mfts_found
    }

    /// Stored frame counter (output frames).
    /// # Examples
    ///
    /// ```ignore
    /// // Call `frame_counter` with valid arguments.
    /// let _ = frame_counter();
    /// ```
    pub fn frame_counter(&self) -> u64 {
        self.frame_counter
    }

    /// Reusable output buffer (Annex-B bytes) grown to its high-water mark.
    /// Hot path writes here instead of allocating per frame.
    pub fn output_buffer(&self) -> &[u8] {
        &self.output_buf
    }

    /// Mutable access to the reusable output buffer.
    pub fn output_buffer_mut(&mut self) -> &mut Vec<u8> {
        &mut self.output_buf
    }

    /// MFT I/O bookkeeping snapshot.
    pub fn io_state(&self) -> crate::mft::MftIoState {
        self.io_state
    }

    fn teardown(&mut self) {
        // Dropping the COM objects releases the D3D11 device/context and any
        // (future) MFT. Reset all per-session state so a dropped encoder is idle.
        // An externally supplied device is retained for reuse.
        if self.owns_device {
            self.device = None;
            self.context = None;
        }
        self.config = None;
        self.mfts_found = 0;
        self.frame_counter = 0;
        self.output_buf.clear();
        self.bitrate_kbps = 0;
        self.fps = 0;
        self.ltr = LtrState::default();
        self.input_ring.reset();
        self.io_state = crate::mft::MftIoState::new();
    }

    fn check_thread(&mut self) -> Result<()> {
        let tid = std::thread::current().id();
        match self.thread_id {
            None => {
                self.thread_id = Some(tid);
                Ok(())
            }
            Some(t) if t == tid => Ok(()),
            _ => Err(Error::invalid_state("encoder used from the wrong thread")),
        }
    }

    /// Use a device owned by another component (for example the capturer) so
    /// capture textures can be consumed without a copy. Tears down any running
    /// session first. The encoder does not release an externally supplied device.
    pub fn with_device(&mut self, device: ID3D11Device) {
        self.teardown();
        self.device = Some(device);
        self.context = None;
        self.owns_device = false;
    }

    /// Current color information of the encoded stream (SDR by default).
    pub fn color(&self) -> ColorInfo {
        self.color
    }

    /// Set the color information (primaries / transfer / matrix) of the encoded
    /// stream. Use [`sr_core::ColorInfo::HDR10`] or [`sr_core::ColorInfo::HLG`]
    /// for HDR streams. Stored now; applied to the session when wired.
    pub fn set_color(&mut self, color: ColorInfo) -> Result<()> {
        self.color = color;
        Ok(())
    }

    /// Whether Long-Term Reference frames are enabled for this encoder.
    pub fn ltr_enabled(&self) -> bool {
        self.ltr.enabled
    }

    /// Enable or disable LTR (effective on next `configure`).
    pub fn set_ltr_enabled(&mut self, enabled: bool) {
        self.ltr.set_enabled(enabled);
    }

    /// Token reported by the most recent encoded LTR frame, if any.
    pub fn last_ltr_token(&self) -> Option<i64> {
        self.ltr.last_token
    }

    /// Record the token of the most recent LTR frame.
    pub fn set_last_ltr_token(&mut self, token: i64) {
        self.ltr.set_last_token(token);
    }

    /// Tell the encoder that the remote has received these LTR tokens.
    pub fn acknowledge_ltr(&mut self, tokens: &[i64]) {
        self.ltr.acknowledge(tokens);
    }

    /// Request a refresh frame on the next encode (reference-frame invalidation).
    pub fn request_ltr_refresh(&mut self) {
        self.ltr.request_refresh();
    }

    /// Consume a pending LTR refresh request.
    pub fn take_ltr_refresh(&mut self) -> bool {
        self.ltr.take_refresh()
    }

    /// Access the encoder input-sample ring cursor.
    pub fn input_ring(&self) -> &crate::ring::RingCursor {
        &self.input_ring
    }

    /// Mutable access to the encoder input-sample ring cursor.
    pub fn input_ring_mut(&mut self) -> &mut crate::ring::RingCursor {
        &mut self.input_ring
    }

    fn create_device(&mut self) -> Result<()> {
        if let Some(device) = self.device.as_ref() {
            if self.context.is_none() {
                // SAFETY: `device` is a valid COM object obtained from either
                // d3d::create_device or an externally supplied capturer device.
                let context = unsafe { device.GetImmediateContext() }
                    .map_err(|e| Error::platform(e.to_string()))?;
                self.context = Some(context);
            }
            self.owns_device = false;
            return Ok(());
        }
        let (device, context) = d3d::create_device()?;
        self.device = Some(device);
        self.context = Some(context);
        self.owns_device = true;
        Ok(())
    }

    fn enumerate_mfts(&mut self, codec: Codec) -> Result<u32> {
        // Map codec to MFT output subtype GUID (well-known).
        let output_subtype = match codec {
            Codec::H264 => windows::core::GUID::from_u128(0x34363248_0000_0010_8000_00aa00389b71), // MFVideoFormat_H264
            Codec::Hevc => windows::core::GUID::from_u128(0x35345648_0000_0010_8000_00aa00389b71), // MFVideoFormat_HEVC
            Codec::Av1 => windows::core::GUID::from_u128(0x31305641_0000_0010_8000_00aa00389b71), // MFVideoFormat_AV1 (best effort)
        };
        let input_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: windows::Win32::Media::MediaFoundation::MFVideoFormat_NV12,
        };
        let output_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: output_subtype,
        };
        let count = d3d::count_mfts(MFT_CATEGORY_VIDEO_ENCODER, &input_info, &output_info)?;
        Ok(count)
    }
}

impl Default for WindowsEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for WindowsEncoder {
    fn drop(&mut self) {
        self.teardown();
    }
}

impl VideoEncoder for WindowsEncoder {
    fn caps(&self) -> EncoderCaps {
        use std::sync::OnceLock;
        static CACHED: OnceLock<EncoderCaps> = OnceLock::new();
        CACHED
            .get_or_init(|| EncoderCaps {
                backend: "media-foundation",
                codecs: vec![Codec::H264, Codec::Hevc, Codec::Av1],
                formats: vec![PixelFormat::Bgra8, PixelFormat::Nv12, PixelFormat::P010],
                hardware: true,
                dynamic_bitrate: true,
                dynamic_fps: true,
                forced_keyframes: true,
                max_width: 4096,
                max_height: 4096,
                max_fps: 240,
            })
            .clone()
    }

    fn configure(&mut self, config: &EncoderConfig) -> Result<()> {
        self.check_thread()?;
        config.validate()?;
        if !crate::robust::codec_dimensions_ok(config.width, config.height) {
            return Err(Error::invalid_argument(
                "encoder dimensions exceed backend maximum or are not 4:2:0 aligned",
            ));
        }
        // Tear down any running session first (idle teardown).
        self.teardown();
        self.bitrate_kbps = config.bitrate_kbps;
        self.fps = config.fps;
        if let Err(e) = self.create_device() {
            self.teardown();
            return Err(e);
        }
        let count = self.enumerate_mfts(config.codec)?;
        self.mfts_found = count;
        if count == 0 {
            self.teardown();
            return Err(Error::platform("no hardware encoder MFT found for codec"));
        }
        self.config = Some(Box::new(config.clone()));
        self.frame_counter = 0;
        // LTR follows the low-latency setting of the config (reference-frame
        // invalidation), mirroring the apple backend.
        self.ltr = LtrState::new(config.low_latency);
        // Pre-size the reusable output buffer to the raw frame size (an upper
        // bound for a compressed access unit) so the hot path never grows it.
        let raw = (config.width as usize).saturating_mul(config.height as usize);
        if self.output_buf.capacity() < raw {
            self.output_buf
                .reserve(raw.saturating_sub(self.output_buf.len()));
        }
        self.output_buf.clear();
        Ok(())
    }

    fn encode(
        &mut self,
        frame: &CapturedFrame,
        force_keyframe: bool,
    ) -> Result<Option<EncodedFrame>> {
        self.check_thread()?;
        if self.config.is_none() {
            return Err(Error::invalid_state("encoder not configured"));
        }
        // Reserve an input slot in the sample ring (zero per-frame alloc).
        // The MFT ProcessInput/ProcessOutput plumbing is validated on Windows
        // hardware; on this build we roll the slot back and report unsupported
        // instead of panicking.
        let slot = match self.input_ring.reserve_write() {
            Some(s) => s,
            None => {
                return Err(Error::platform("encoder input ring full"));
            }
        };
        self.io_state.record_input();
        let _ = (frame, force_keyframe, slot);
        // Roll back the reserved slot since no MFT consumed it.
        self.input_ring.cancel_write();
        self.io_state.record_drop();
        Err(Error::unsupported(
            "Media Foundation encode path is not wired in this build",
        ))
    }

    fn set_bitrate(&mut self, kbps: u32) -> Result<()> {
        self.check_thread()?;
        self.bitrate_kbps = kbps;
        // Reconfigure without session restart once the MFT is wired.
        Ok(())
    }

    fn set_fps(&mut self, fps: u32) -> Result<()> {
        self.check_thread()?;
        if fps == 0 {
            return Err(Error::invalid_argument("fps must be non-zero"));
        }
        self.fps = fps;
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        self.check_thread()?;
        Ok(())
    }
}

/// # Examples
///
/// ```ignore
/// // Call `encoder_caps` with valid arguments.
/// let _ = encoder_caps();
/// ```
pub fn encoder_caps() -> EncoderCaps {
    WindowsEncoder::new().caps()
}

/// Create an encoder wired to an externally supplied D3D11 device (for example
/// the capturer's device) so captured textures can be consumed without a copy.
/// Windows-only; returns a boxed trait object for host integration.
#[cfg(target_os = "windows")]
pub fn default_encoder_with_device(
    device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
) -> Box<dyn sr_core::VideoEncoder> {
    let mut enc = WindowsEncoder::new();
    enc.with_device(device);
    Box::new(enc)
}
