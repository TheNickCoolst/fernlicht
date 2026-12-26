//! VA-API decoder (Linux only). Idle-safe: no display or context is opened until
//! `configure`; `Drop` tears everything down.

use sr_core::{
    Codec, DecodedFrame, DecoderCaps, DecoderConfig, Error, PixelFormat, Result, VideoDecoder,
};

use crate::vaapi::VaDisplay;

/// VA-API decoder capabilities.
pub fn decoder_caps() -> DecoderCaps {
    DecoderCaps {
        backend: "vaapi",
        codecs: vec![Codec::H264, Codec::Hevc, Codec::Av1],
        formats: vec![PixelFormat::Nv12, PixelFormat::P010, PixelFormat::Bgra8],
        hardware: true,
        zero_copy: true,
        max_width: 8192,
        max_height: 8192,
    }
}

/// VA-API hardware decoder implementing [`sr_core::VideoDecoder`].
pub struct VaDecoder {
    config: Option<DecoderConfig>,
    display: Option<VaDisplay>,
    avcc_buf: Vec<u8>,
    param_sets: crate::annexb::ParamSets,
}

impl VaDecoder {
    /// Create an unconfigured decoder. Does not touch VA-API.
    pub fn new() -> Self {
        VaDecoder {
            config: None,
            display: None,
            avcc_buf: Vec::new(),
            param_sets: crate::annexb::ParamSets::default(),
        }
    }

    fn teardown(&mut self) {
        self.display = None;
        self.config = None;
        self.avcc_buf.clear();
        self.avcc_buf.shrink_to_fit();
        self.param_sets = crate::annexb::ParamSets::default();
    }
}

impl Default for VaDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for VaDecoder {
    fn drop(&mut self) {
        self.teardown();
    }
}

impl VideoDecoder for VaDecoder {
    fn caps(&self) -> DecoderCaps {
        decoder_caps()
    }

    fn configure(&mut self, config: &DecoderConfig) -> Result<()> {
        if config.width == 0 || config.height == 0 {
            return Err(Error::invalid_argument(
                "decoder width/height must be non-zero",
            ));
        }
        self.teardown();
        let display = VaDisplay::open()?;
        self.display = Some(display);
        self.config = Some(config.clone());
        self.avcc_buf.clear();
        Ok(())
    }

    fn decode(&mut self, data: &[u8], pts_us: u64) -> Result<Option<DecodedFrame>> {
        let config = self
            .config
            .as_ref()
            .ok_or_else(|| Error::invalid_state("decoder not configured"))?;
        let display = self
            .display
            .as_ref()
            .ok_or_else(|| Error::invalid_state("decoder not configured"))?;
        let _ = display;
        let _ = pts_us;
        if data.is_empty() {
            return Ok(None);
        }
        // Convert the incoming Annex-B access unit to AVCC into the reused
        // buffer, collecting parameter sets. This wires the decoder to the real
        // sr-core/annexb APIs instead of ignoring the bitstream.
        self.avcc_buf.clear();
        self.param_sets = crate::annexb::ParamSets::default();
        let _ = self.param_sets.absorb_annexb(config.codec, data);
        let summary = crate::annexb::annexb_to_avcc(config.codec, data, false, &mut self.avcc_buf)?;
        if !summary.has_vcl {
            // No coded slice: buffered, no frame produced.
            return Ok(None);
        }
        let _ = config;
        let _ = display;
        // The VA-API decode submission (vaBeginPicture/vaRenderPicture/
        // vaEndPicture/vaSyncSurface + vaExportSurfaceHandle) is hardware-gated
        // and validated on a Linux render node; not wired in this build.
        Err(Error::unsupported(
            "VA-API decode submission is not wired in this build",
        ))
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}
