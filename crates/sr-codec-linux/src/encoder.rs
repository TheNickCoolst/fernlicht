//! VA-API encoder (Linux only). Idle-safe: no display or session is opened until
//! `configure`; `Drop` tears everything down, so an unconfigured or dropped
//! encoder costs nothing.

use sr_core::{
    CapturedFrame, Codec, EncodedFrame, EncoderCaps, EncoderConfig, Error, PixelFormat, Result,
    VideoEncoder,
};

use crate::ffi::VASurfaceID;
use crate::vaapi::VaDisplay;

/// VA-API encoder capabilities.
pub fn encoder_caps() -> EncoderCaps {
    EncoderCaps {
        backend: "vaapi",
        codecs: vec![Codec::H264, Codec::Hevc, Codec::Av1],
        formats: vec![PixelFormat::Nv12, PixelFormat::P010, PixelFormat::Bgra8],
        hardware: true,
        dynamic_bitrate: true,
        dynamic_fps: true,
        forced_keyframes: true,
        max_width: 8192,
        max_height: 8192,
        max_fps: 120,
    }
}

/// VA-API hardware encoder implementing [`sr_core::VideoEncoder`].
pub struct VaEncoder {
    config: Option<EncoderConfig>,
    display: Option<VaDisplay>,
    frame_id: u32,
    first_frame: bool,
    /// Set when the caller (or loss recovery) asks for an IDR; consumed by
    /// the next successful `encode`.
    pending_keyframe: bool,
    /// Number of keyframes requested so far (diagnostic).
    keyframe_requests: u32,
    last_keyframe_pts_us: Option<u64>,
    bitrate_kbps: u32,
    fps: u32,
    /// Reusable CPU conversion buffers (Y + UV) for the BGRA fallback path.
    y_buf: Vec<u8>,
    uv_buf: Vec<u8>,
    /// VA surfaces imported from DMA-BUF frames, kept alive for the session.
    imported_surfaces: Vec<VASurfaceID>,
}

impl VaEncoder {
    /// Create an unconfigured encoder. Does not touch VA-API.
    pub fn new() -> Self {
        VaEncoder {
            config: None,
            display: None,
            frame_id: 0,
            first_frame: true,
            pending_keyframe: false,
            keyframe_requests: 0,
            last_keyframe_pts_us: None,
            bitrate_kbps: 0,
            fps: 0,
            y_buf: Vec::new(),
            uv_buf: Vec::new(),
            imported_surfaces: Vec::with_capacity(4),
        }
    }

    /// Request an IDR keyframe on the next `encode` call (reference-frame
    /// invalidation / loss recovery). Safe to call before `configure`.
    pub fn request_keyframe(&mut self) {
        self.pending_keyframe = true;
        self.keyframe_requests = self.keyframe_requests.saturating_add(1);
    }

    /// True if a keyframe is pending for the next frame.
    pub fn pending_keyframe(&self) -> bool {
        self.pending_keyframe || self.first_frame
    }

    /// Number of keyframe requests recorded so far.
    pub fn keyframe_request_count(&self) -> u32 {
        self.keyframe_requests
    }

    fn teardown(&mut self) {
        // Destroy any imported DMA-BUF surfaces before dropping the display.
        if let Some(display) = &self.display {
            display.destroy_surfaces(&self.imported_surfaces);
        }
        self.imported_surfaces.clear();
        self.imported_surfaces.shrink_to_fit();
        // Dropping the display calls vaTerminate and closes the DRM fd.
        self.display = None;
        self.config = None;
        self.frame_id = 0;
        self.first_frame = true;
        self.pending_keyframe = false;
        self.keyframe_requests = 0;
        self.last_keyframe_pts_us = None;
        self.y_buf.clear();
        self.y_buf.shrink_to_fit();
        self.uv_buf.clear();
        self.uv_buf.shrink_to_fit();
    }
}

impl Default for VaEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for VaEncoder {
    fn drop(&mut self) {
        self.teardown();
    }
}

impl VideoEncoder for VaEncoder {
    fn caps(&self) -> EncoderCaps {
        encoder_caps()
    }

    fn configure(&mut self, config: &EncoderConfig) -> Result<()> {
        config.validate()?;
        // Tear down any running session first (idle teardown).
        self.teardown();

        // Open the VA display lazily; if no render node is available the
        // caller gets `Unsupported` and the encoder stays idle.
        let display = VaDisplay::open()?;
        self.display = Some(display);
        self.config = Some(config.clone());
        self.frame_id = 0;
        self.first_frame = true;
        self.pending_keyframe = false;
        self.keyframe_requests = 0;
        self.last_keyframe_pts_us = None;
        self.bitrate_kbps = config.bitrate_kbps;
        self.fps = config.fps;
        Ok(())
    }

    fn encode(
        &mut self,
        frame: &CapturedFrame,
        force_keyframe: bool,
    ) -> Result<Option<EncodedFrame>> {
        let config = self
            .config
            .as_ref()
            .ok_or_else(|| Error::invalid_state("encoder not configured"))?;
        let display = self
            .display
            .as_ref()
            .ok_or_else(|| Error::invalid_state("encoder not configured"))?;

        if frame.size.width != config.width || frame.size.height != config.height {
            return Err(Error::invalid_argument(format!(
                "frame is {}x{}, encoder configured for {}x{}",
                frame.size.width, frame.size.height, config.width, config.height
            )));
        }

        // Idle-safe: no busy wait. The VA-API path below is synchronous and
        // blocks on OS primitives (vaSyncSurface). When no display is open we
        // already returned above.

        // Handle the input surface: zero-copy DMA-BUF import or CPU fallback
        // conversion. The actual MFT/VA encode submission is hardware-gated and
        // tracked in `## Next`; we validate and prepare inputs here so the
        // integration with sr-capture-linux / sr-core is real.
        match frame.surface {
            sr_core::NativeSurface::Cpu(ref cpu) => {
                // CPU fallback: convert BGRA -> NV12 into reusable buffers.
                if cpu.format == sr_core::PixelFormat::Bgra8 {
                    let w = frame.size.width as usize;
                    let h = frame.size.height as usize;
                    let y_bytes = w * h;
                    let uv_bytes = (w * h) / 2;
                    if self.y_buf.len() != y_bytes {
                        self.y_buf.resize(y_bytes, 0);
                    }
                    if self.uv_buf.len() != uv_bytes {
                        self.uv_buf.resize(uv_bytes, 0);
                    }
                    if let Some(plane) = cpu.planes.first() {
                        crate::convert::bgra_to_nv12(
                            &plane.data,
                            plane.stride,
                            w,
                            h,
                            &mut self.y_buf,
                            w,
                            &mut self.uv_buf,
                            w,
                        );
                    }
                }
            }
            sr_core::NativeSurface::DmaBuf(ref dmabuf) => {
                // Zero-copy import via DRM PRIME 2.
                let id = display.import_dmabuf(dmabuf)?;
                self.imported_surfaces.push(id);
            }
        }

        if force_keyframe {
            self.pending_keyframe = true;
            self.keyframe_requests = self.keyframe_requests.saturating_add(1);
        }
        if self.first_frame {
            self.pending_keyframe = true;
        }

        // Clean up any surfaces imported during input preparation so we do
        // not leak VA surfaces on the (currently unsupported) submission path.
        if let Some(display) = &self.display {
            display.destroy_surfaces(&self.imported_surfaces);
        }
        self.imported_surfaces.clear();
        self.first_frame = false;

        // The VA-API encode submission (vaBeginPicture/vaRenderPicture/
        // vaEndPicture/vaSyncSurface) is hardware-gated and validated on a
        // Linux render node; not wired in this build. Return a clear error.
        Err(Error::unsupported(
            "VA-API encode submission is not wired in this build",
        ))
    }

    fn set_bitrate(&mut self, kbps: u32) -> Result<()> {
        if kbps == 0 {
            return Err(Error::invalid_argument("bitrate must be non-zero"));
        }
        let Some(c) = &mut self.config else {
            return Err(Error::invalid_state("encoder not configured"));
        };
        c.bitrate_kbps = kbps;
        self.bitrate_kbps = kbps;
        Ok(())
    }

    fn set_fps(&mut self, fps: u32) -> Result<()> {
        if fps == 0 {
            return Err(Error::invalid_argument("fps must be non-zero"));
        }
        let Some(c) = &mut self.config else {
            return Err(Error::invalid_state("encoder not configured"));
        };
        c.fps = fps;
        self.fps = fps;
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}
