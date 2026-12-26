//! Non-Linux stub: the public API exists so the workspace builds everywhere,
//! but every operation returns `Error::Unsupported`.

use sr_core::{
    CapturedFrame, DecodedFrame, DecoderCaps, DecoderConfig, EncodedFrame, EncoderCaps,
    EncoderConfig, Error, Result, VideoDecoder, VideoEncoder,
};

/// Stub encoder (not Linux).
pub struct VaEncoder;

impl VaEncoder {
    /// Create a stub encoder.
    pub fn new() -> Self {
        VaEncoder
    }
}

impl Default for VaEncoder {
    fn default() -> Self {
        Self::new()
    }
}

fn unsupported_encoder_caps() -> EncoderCaps {
    EncoderCaps {
        backend: "vaapi",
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

impl VideoEncoder for VaEncoder {
    fn caps(&self) -> EncoderCaps {
        unsupported_encoder_caps()
    }
    fn configure(&mut self, config: &EncoderConfig) -> Result<()> {
        config.validate()?;
        Err(Error::unsupported(
            "VA-API encoding is only available on Linux",
        ))
    }
    fn encode(
        &mut self,
        _frame: &CapturedFrame,
        _force_keyframe: bool,
    ) -> Result<Option<EncodedFrame>> {
        Err(Error::unsupported(
            "VA-API encoding is only available on Linux",
        ))
    }
    fn set_bitrate(&mut self, _kbps: u32) -> Result<()> {
        Err(Error::unsupported(
            "VA-API encoding is only available on Linux",
        ))
    }
    fn set_fps(&mut self, _fps: u32) -> Result<()> {
        Err(Error::unsupported(
            "VA-API encoding is only available on Linux",
        ))
    }
}

/// Stub decoder (not Linux).
pub struct VaDecoder;

impl VaDecoder {
    /// Create a stub decoder.
    pub fn new() -> Self {
        VaDecoder
    }
}

impl Default for VaDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoDecoder for VaDecoder {
    fn caps(&self) -> DecoderCaps {
        DecoderCaps {
            backend: "vaapi",
            codecs: Vec::new(),
            formats: Vec::new(),
            hardware: false,
            zero_copy: false,
            max_width: 0,
            max_height: 0,
        }
    }
    fn configure(&mut self, config: &DecoderConfig) -> Result<()> {
        if config.width == 0 || config.height == 0 {
            return Err(Error::invalid_argument(
                "decoder width/height must be non-zero",
            ));
        }
        Err(Error::unsupported(
            "VA-API decoding is only available on Linux",
        ))
    }
    fn decode(&mut self, data: &[u8], _pts_us: u64) -> Result<Option<DecodedFrame>> {
        if data.is_empty() {
            return Ok(None);
        }
        Err(Error::unsupported(
            "VA-API decoding is only available on Linux",
        ))
    }
}

/// Caps of the stub encoder.
pub fn encoder_caps() -> EncoderCaps {
    unsupported_encoder_caps()
}

/// Caps of the stub decoder.
pub fn decoder_caps() -> DecoderCaps {
    DecoderCaps {
        backend: "vaapi",
        codecs: Vec::new(),
        formats: Vec::new(),
        hardware: false,
        zero_copy: false,
        max_width: 0,
        max_height: 0,
    }
}
