//! Windows (Media Foundation) video decoder (D3D11VA).

#![cfg(target_os = "windows")]

use std::thread::ThreadId;

use crate::d3d;
use sr_core::{
    Codec, ColorInfo, DecodedFrame, DecoderCaps, DecoderConfig, Error, PixelFormat, Result,
    VideoDecoder,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Media::MediaFoundation::*;

/// Windows video decoder (Media Foundation / D3D11VA backend).
/// # Examples
///
/// ```ignore
/// let _ = WindowsDecoder::new();
/// ```
pub struct WindowsDecoder {
    /// Boxed so the struct stays small when idle.
    config: Option<Box<DecoderConfig>>,
    thread_id: Option<ThreadId>,
    device: Option<ID3D11Device>,
    context: Option<ID3D11DeviceContext>,
    mfts_found: u32,
    /// Reusable scratch buffer for Annex-B parsing, grown to high-water mark.
    scratch: Vec<u8>,
    /// Color information of the decoded stream.
    color: ColorInfo,
    /// Fixed-capacity ring of decoder output textures (present-hold tracking).
    output_ring: crate::ring::TextureRing,
    /// MFT I/O bookkeeping (input/output/drop counts).
    io_state: crate::mft::MftIoState,
}

impl WindowsDecoder {
    /// Create an unconfigured decoder.
    /// # Examples
    ///
    /// ```ignore
    /// // Call `new` with valid arguments.
    /// let _ = new();
    /// ```
    pub fn new() -> Self {
        WindowsDecoder {
            config: None,
            thread_id: None,
            device: None,
            context: None,
            mfts_found: 0,
            scratch: Vec::new(),
            color: ColorInfo::default(),
            output_ring: crate::ring::TextureRing::new(crate::ring::DECODER_OUTPUT_RING),
            io_state: crate::mft::MftIoState::new(),
        }
    }

    /// # Examples
    ///
    /// ```ignore
    /// // Call `mfts_found` with valid arguments.
    /// let _ = mfts_found();
    /// ```
    pub fn mfts_found(&self) -> u32 {
        self.mfts_found
    }

    /// Current color information of the decoded stream (SDR by default).
    pub fn color(&self) -> ColorInfo {
        self.color
    }

    /// Set the color information expected for the decoded stream.
    pub fn set_color(&mut self, color: ColorInfo) {
        self.color = color;
    }

    /// Access the decoder output-texture ring.
    pub fn output_ring(&self) -> &crate::ring::TextureRing {
        &self.output_ring
    }

    /// Mutable access to the decoder output-texture ring.
    pub fn output_ring_mut(&mut self) -> &mut crate::ring::TextureRing {
        &mut self.output_ring
    }

    /// MFT I/O bookkeeping snapshot.
    pub fn io_state(&self) -> crate::mft::MftIoState {
        self.io_state
    }

    fn teardown(&mut self) {
        self.device = None;
        self.context = None;
        self.config = None;
        self.mfts_found = 0;
        self.scratch.clear();
        self.output_ring.reset();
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
            _ => Err(Error::invalid_state("decoder used from the wrong thread")),
        }
    }

    fn create_device(&mut self) -> Result<()> {
        let (device, context) = d3d::create_device()?;
        self.device = Some(device);
        self.context = Some(context);
        Ok(())
    }

    fn enumerate_mfts(&mut self, codec: Codec) -> Result<u32> {
        let input_subtype = match codec {
            Codec::H264 => windows::core::GUID::from_u128(0x34363248_0000_0010_8000_00aa00389b71),
            Codec::Hevc => windows::core::GUID::from_u128(0x35345648_0000_0010_8000_00aa00389b71),
            Codec::Av1 => windows::core::GUID::from_u128(0x31305641_0000_0010_8000_00aa00389b71),
        };
        let input_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: input_subtype,
        };
        let output_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: windows::Win32::Media::MediaFoundation::MFVideoFormat_NV12,
        };
        let count = d3d::count_mfts(MFT_CATEGORY_VIDEO_DECODER, &input_info, &output_info)?;
        Ok(count)
    }
}

impl Default for WindowsDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for WindowsDecoder {
    fn drop(&mut self) {
        self.teardown();
    }
}

impl VideoDecoder for WindowsDecoder {
    fn caps(&self) -> DecoderCaps {
        use std::sync::OnceLock;
        static CACHED: OnceLock<DecoderCaps> = OnceLock::new();
        CACHED
            .get_or_init(|| DecoderCaps {
                backend: "media-foundation-d3d11va",
                codecs: vec![Codec::H264, Codec::Hevc, Codec::Av1],
                formats: vec![PixelFormat::Nv12, PixelFormat::Bgra8, PixelFormat::P010],
                hardware: true,
                zero_copy: true,
                max_width: 4096,
                max_height: 4096,
            })
            .clone()
    }

    fn configure(&mut self, config: &DecoderConfig) -> Result<()> {
        self.check_thread()?;
        config.validate()?;
        if (config.width != 0 && config.width > crate::robust::MAX_FRAME_DIMENSION)
            || (config.height != 0 && config.height > crate::robust::MAX_FRAME_DIMENSION)
        {
            self.teardown();
            return Err(Error::invalid_argument(
                "decoder dimensions exceed backend maximum",
            ));
        }
        self.teardown();
        if let Err(e) = self.create_device() {
            self.teardown();
            return Err(e);
        }
        let count = self.enumerate_mfts(config.codec)?;
        self.mfts_found = count;
        if count == 0 {
            self.teardown();
            return Err(Error::platform("no hardware decoder MFT found for codec"));
        }
        self.config = Some(Box::new(config.clone()));
        // Pre-size reusable scratch to a modest bound; it grows to its
        // high-water mark and is reused across frames (capacity retained).
        if self.scratch.capacity() < 64 * 1024 {
            self.scratch.reserve(64 * 1024 - self.scratch.len());
        }
        self.scratch.clear();
        Ok(())
    }

    fn decode(&mut self, data: &[u8], pts_us: u64) -> Result<Option<DecodedFrame>> {
        self.check_thread()?;
        if self.config.is_none() {
            return Err(Error::invalid_state("decoder not configured"));
        }
        // Acquire an output texture slot (present-hold tracking).
        let slot = match self.output_ring.acquire_decode() {
            Some(s) => s,
            None => {
                return Err(Error::platform("decoder output ring full"));
            }
        };
        self.io_state.record_input();
        let _ = (data, pts_us, slot);
        // Roll back: no MFT produced a frame on this build.
        self.output_ring.release_decode(slot);
        self.io_state.record_drop();
        Err(Error::unsupported(
            "Media Foundation decode path is not wired in this build",
        ))
    }

    fn flush(&mut self) -> Result<()> {
        self.check_thread()?;
        Ok(())
    }
}

/// # Examples
///
/// ```ignore
/// // Call `decoder_caps` with valid arguments.
/// let _ = decoder_caps();
/// ```
pub fn decoder_caps() -> DecoderCaps {
    WindowsDecoder::new().caps()
}
