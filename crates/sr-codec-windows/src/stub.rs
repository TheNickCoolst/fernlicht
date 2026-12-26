//! Non-Windows stub: the public API exists so the workspace builds everywhere,
//! but every operation returns [`sr_core::Error::Unsupported`].

use sr_core::{
    CapturedFrame, DecodedFrame, DecoderCaps, DecoderConfig, EncodedFrame, EncoderCaps,
    EncoderConfig, Error, Result, VideoDecoder, VideoEncoder,
};

/// Stub encoder (not Windows).
/// # Examples
///
/// ```ignore
/// let _ = WindowsEncoder::new();
/// ```
pub struct WindowsEncoder {
    color: sr_core::ColorInfo,
    ltr: crate::ltr::LtrState,
}

impl WindowsEncoder {
    /// Create a stub encoder.
    /// # Examples
    ///
    /// ```ignore
    /// // Call `new` with valid arguments.
    /// let _ = new();
    /// ```
    pub fn new() -> Self {
        WindowsEncoder {
            color: sr_core::ColorInfo::default(),
            ltr: crate::ltr::LtrState::default(),
        }
    }

    /// Current color information of the encoded stream (SDR by default).
    pub fn color(&self) -> sr_core::ColorInfo {
        self.color
    }

    /// Set the color information of the encoded stream.
    pub fn set_color(&mut self, color: sr_core::ColorInfo) -> sr_core::Result<()> {
        self.color = color;
        Ok(())
    }

    /// Whether Long-Term Reference frames are enabled.
    pub fn ltr_enabled(&self) -> bool {
        self.ltr.enabled
    }

    /// Enable or disable LTR.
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

    /// Request a refresh frame on the next encode.
    pub fn request_ltr_refresh(&mut self) {
        self.ltr.request_refresh();
    }

    /// Consume a pending LTR refresh request.
    pub fn take_ltr_refresh(&mut self) -> bool {
        self.ltr.take_refresh()
    }
}

impl Default for WindowsEncoder {
    fn default() -> Self {
        Self::new()
    }
}

fn unsupported_encoder_caps() -> EncoderCaps {
    EncoderCaps {
        backend: "windows-stub",
        codecs: Vec::new(),
        formats: Vec::new(),
        hardware: false,
        dynamic_bitrate: false,
        dynamic_fps: false,
        forced_keyframes: false,
        max_width: 0,
        max_height: 0,
        max_fps: 0,
    }
}

impl VideoEncoder for WindowsEncoder {
    fn caps(&self) -> EncoderCaps {
        unsupported_encoder_caps()
    }
    fn configure(&mut self, config: &EncoderConfig) -> Result<()> {
        config.validate()?;
        if !crate::robust::codec_dimensions_ok(config.width, config.height) {
            return Err(Error::invalid_argument(
                "encoder dimensions exceed backend maximum or are not 4:2:0 aligned",
            ));
        }
        Err(Error::unsupported("sr-codec-windows requires Windows"))
    }
    fn encode(
        &mut self,
        frame: &CapturedFrame,
        _force_keyframe: bool,
    ) -> Result<Option<EncodedFrame>> {
        if frame.size.width == 0 || frame.size.height == 0 {
            return Err(Error::invalid_argument(
                "captured frame dimensions must be non-zero",
            ));
        }
        let _ = frame;
        Err(Error::unsupported("sr-codec-windows requires Windows"))
    }
    fn set_bitrate(&mut self, kbps: u32) -> Result<()> {
        if kbps == 0 {
            return Err(Error::invalid_argument("bitrate must be non-zero"));
        }
        Err(Error::unsupported("sr-codec-windows requires Windows"))
    }
    fn set_fps(&mut self, fps: u32) -> Result<()> {
        if fps == 0 {
            return Err(Error::invalid_argument("fps must be non-zero"));
        }
        Err(Error::unsupported("sr-codec-windows requires Windows"))
    }
}

/// Stub decoder (not Windows).
/// # Examples
///
/// ```ignore
/// let _ = WindowsDecoder::new();
/// ```
pub struct WindowsDecoder {
    color: sr_core::ColorInfo,
}

impl WindowsDecoder {
    /// Create a stub decoder.
    /// # Examples
    ///
    /// ```ignore
    /// // Call `new` with valid arguments.
    /// let _ = new();
    /// ```
    pub fn new() -> Self {
        WindowsDecoder {
            color: sr_core::ColorInfo::default(),
        }
    }

    /// Current color information of the decoded stream.
    pub fn color(&self) -> sr_core::ColorInfo {
        self.color
    }

    /// Set the color information expected for the decoded stream.
    pub fn set_color(&mut self, color: sr_core::ColorInfo) {
        self.color = color;
    }
}

impl Default for WindowsDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoDecoder for WindowsDecoder {
    fn caps(&self) -> DecoderCaps {
        DecoderCaps {
            backend: "windows-stub",
            codecs: Vec::new(),
            formats: Vec::new(),
            hardware: false,
            zero_copy: false,
            max_width: 0,
            max_height: 0,
        }
    }
    fn configure(&mut self, config: &DecoderConfig) -> Result<()> {
        config.validate()?;
        if config.width == 0 || config.height == 0 {
            return Err(Error::invalid_argument(
                "decoder width/height must be non-zero",
            ));
        }
        if config.width > crate::robust::MAX_FRAME_DIMENSION
            || config.height > crate::robust::MAX_FRAME_DIMENSION
        {
            return Err(Error::invalid_argument(
                "decoder dimensions exceed backend maximum",
            ));
        }
        let _ = config;
        Err(Error::unsupported("sr-codec-windows requires Windows"))
    }
    fn decode(&mut self, data: &[u8], _pts_us: u64) -> Result<Option<DecodedFrame>> {
        if data.is_empty() {
            return Ok(None);
        }
        crate::robust::validate_input_size(data)?;
        Err(Error::unsupported("sr-codec-windows requires Windows"))
    }
}

/// # Examples
///
/// ```ignore
/// // Call `encoder_caps` with valid arguments.
/// let _ = encoder_caps();
/// ```
pub fn encoder_caps() -> EncoderCaps {
    unsupported_encoder_caps()
}

/// # Examples
///
/// ```ignore
/// // Call `decoder_caps` with valid arguments.
/// let _ = decoder_caps();
/// ```
pub fn decoder_caps() -> DecoderCaps {
    DecoderCaps {
        backend: "windows-stub",
        codecs: Vec::new(),
        formats: Vec::new(),
        hardware: false,
        zero_copy: false,
        max_width: 0,
        max_height: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sr_core::{CapturedFrame, DecoderConfig, EncoderConfig, VideoDecoder, VideoEncoder};

    #[test]
    fn stub_encoder_caps_empty() {
        let e = WindowsEncoder::new();
        let c = e.caps();
        assert_eq!(c.backend, "windows-stub");
        assert!(!c.hardware);
        assert_eq!(c.max_width, 0);
    }

    #[test]
    fn stub_encoder_ops_unsupported() {
        let mut e = WindowsEncoder::new();
        let cfg = EncoderConfig::default();
        assert!(e.configure(&cfg).is_err());
        let frame = CapturedFrame::new(
            0,
            sr_core::Resolution::new(4, 4),
            sr_core::PixelFormat::Bgra8,
            sr_core::NativeSurface::Cpu(sr_core::CpuFrame::zeroed(
                sr_core::PixelFormat::Bgra8,
                4,
                4,
            )),
        );
        assert!(e.encode(&frame, false).is_err());
        assert!(e.set_bitrate(1000).is_err());
        assert!(e.set_fps(60).is_err());
    }

    #[test]
    fn stub_decoder_ops_unsupported() {
        let mut d = WindowsDecoder::new();
        let cfg = DecoderConfig::default();
        assert!(d.configure(&cfg).is_err());
        assert!(d.decode(&[0u8; 4], 0).is_err());
        let c = d.caps();
        assert_eq!(c.backend, "windows-stub");
        assert!(!c.zero_copy);
    }

    #[test]
    fn stub_caps_functions_match() {
        assert_eq!(encoder_caps().backend, "windows-stub");
        assert_eq!(decoder_caps().backend, "windows-stub");
    }

    #[test]
    fn stub_encoder_rejects_oversized_dimensions() {
        let mut e = WindowsEncoder::new();
        let cfg = EncoderConfig {
            width: 8192,
            height: 8192,
            ..Default::default()
        };
        assert!(e.configure(&cfg).is_err());
    }

    #[test]
    fn stub_decoder_rejects_oversized_dimensions() {
        let mut d = WindowsDecoder::new();
        let cfg = DecoderConfig {
            width: 8192,
            height: 8192,
            ..Default::default()
        };
        assert!(d.configure(&cfg).is_err());
    }
}
