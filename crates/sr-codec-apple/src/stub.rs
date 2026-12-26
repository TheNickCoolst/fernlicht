//! Non-macOS stub: the public API exists so the workspace builds everywhere,
//! but every operation returns `Error::Unsupported`.

use sr_core::{
    CapturedFrame, DecodedFrame, DecoderCaps, DecoderConfig, EncodedFrame, EncoderCaps,
    EncoderConfig, Error, Result, VideoDecoder, VideoEncoder,
};

/// Stub encoder (not macOS).
///
/// # Examples
///
/// ```
/// use sr_codec_apple::VtEncoder;
/// let enc = VtEncoder::new();
/// ```
pub struct VtEncoder;

impl VtEncoder {
    /// Create a stub encoder.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_codec_apple::VtEncoder;
    /// let _ = VtEncoder::new();
    /// ```
    pub fn new() -> Self {
        VtEncoder
    }
}

impl Default for VtEncoder {
    fn default() -> Self {
        Self::new()
    }
}

fn unsupported_caps() -> EncoderCaps {
    EncoderCaps {
        backend: "videotoolbox",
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

impl VideoEncoder for VtEncoder {
    fn caps(&self) -> EncoderCaps {
        unsupported_caps()
    }
    fn configure(&mut self, _config: &EncoderConfig) -> Result<()> {
        Err(Error::unsupported(
            "VideoToolbox encoding is only available on macOS",
        ))
    }
    fn encode(
        &mut self,
        _frame: &CapturedFrame,
        _force_keyframe: bool,
    ) -> Result<Option<EncodedFrame>> {
        Err(Error::unsupported(
            "VideoToolbox encoding is only available on macOS",
        ))
    }
    fn set_bitrate(&mut self, _kbps: u32) -> Result<()> {
        Err(Error::unsupported(
            "VideoToolbox encoding is only available on macOS",
        ))
    }
    fn set_fps(&mut self, _fps: u32) -> Result<()> {
        Err(Error::unsupported(
            "VideoToolbox encoding is only available on macOS",
        ))
    }
}

/// Stub decoder (not macOS).
///
/// # Examples
///
/// ```
/// use sr_codec_apple::VtDecoder;
/// let dec = VtDecoder::new();
/// ```
pub struct VtDecoder;

impl VtDecoder {
    /// Create a stub decoder.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_codec_apple::VtDecoder;
    /// let _ = VtDecoder::new();
    /// ```
    pub fn new() -> Self {
        VtDecoder
    }
}

impl Default for VtDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoDecoder for VtDecoder {
    fn caps(&self) -> DecoderCaps {
        DecoderCaps {
            backend: "videotoolbox",
            codecs: Vec::new(),
            formats: Vec::new(),
            hardware: false,
            zero_copy: false,
            max_width: 0,
            max_height: 0,
        }
    }
    fn configure(&mut self, _config: &DecoderConfig) -> Result<()> {
        Err(Error::unsupported(
            "VideoToolbox decoding is only available on macOS",
        ))
    }
    fn decode(&mut self, _data: &[u8], _pts_us: u64) -> Result<Option<DecodedFrame>> {
        Err(Error::unsupported(
            "VideoToolbox decoding is only available on macOS",
        ))
    }
}

/// Caps of the stub encoder.
pub fn encoder_caps() -> EncoderCaps {
    unsupported_caps()
}

/// Caps of the stub decoder.
pub fn decoder_caps() -> DecoderCaps {
    DecoderCaps {
        backend: "videotoolbox",
        codecs: Vec::new(),
        formats: Vec::new(),
        hardware: false,
        zero_copy: false,
        max_width: 0,
        max_height: 0,
    }
}
