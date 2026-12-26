//! VideoToolbox decoder (`VTDecompressionSession`) — macOS only.
//!
//! # Safety
//!
//! This module wraps VideoToolbox / CoreMedia / CoreVideo / CoreFoundation FFI.
//! Every `unsafe` block either calls an Apple framework function with arguments
//! that are valid for the duration of the call, retains/releases CoreFoundation
//! objects following the create-rule, or dereferences a pointer handed back by
//! a framework callback (the decoder keeps the owning `Arc` alive until that
//! callback returns). No pointer is dereferenced after release.

use std::ptr;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use sr_core::av1::SequenceHeader;
use sr_core::{
    Codec, DecodedFrame, DecoderCaps, DecoderConfig, Error, NativeSurface, PixelFormat, Resolution,
    Result, VideoDecoder,
};

use crate::annexb::{self, ParamSets};
use crate::cf::*;
use crate::encoder::{cv_pixel_format, pixel_format_from_cv};

const WAIT_TIMEOUT: Duration = Duration::from_millis(10);
/// What ITU-T H.273 calls a color property that the stream does not tell.
const UNKNOWN_COLOR: i32 = 2;

/// Upper bound on a single Annex-B access unit accepted by the decoder.
/// Prevents a peer from driving unbounded allocations.
///
/// # Examples
///
/// ```
/// use sr_codec_apple::MAX_INPUT_BYTES;
/// assert!(MAX_INPUT_BYTES >= 1024 * 1024);
/// ```
pub const MAX_INPUT_BYTES: usize = 4 * 1024 * 1024;

/// Decoder capabilities of the VideoToolbox backend.
///
/// # Examples
///
/// ```
/// use sr_codec_apple::decoder_caps;
/// let c = decoder_caps();
/// assert!(c.hardware);
/// assert!(c.zero_copy);
/// ```
pub fn decoder_caps() -> DecoderCaps {
    // Only what the graphics hardware does; the processor would take longer
    // than what the better codecs save. AV1 needs an M3 or later.
    let hardware = |codec_type| unsafe { VTIsHardwareDecodeSupported(codec_type) != 0 };
    let mut codecs = vec![Codec::H264];
    if hardware(CODEC_TYPE_HEVC) {
        codecs.push(Codec::Hevc);
    }
    if hardware(CODEC_TYPE_AV1) {
        codecs.push(Codec::Av1);
    }
    DecoderCaps {
        backend: "videotoolbox",
        codecs,
        formats: vec![PixelFormat::Nv12, PixelFormat::Bgra8, PixelFormat::P010],
        hardware: true,
        zero_copy: true,
        max_width: 8192,
        max_height: 8192,
    }
}

struct DecodeSlot {
    state: Mutex<DecodeState>,
    cv: Condvar,
}

struct DecodeState {
    done: bool,
    status: OSStatus,
    image: *mut core::ffi::c_void,
}

// The image buffer handle is only touched while the mutex is held.
unsafe impl Send for DecodeState {}

impl DecodeSlot {
    fn new() -> Arc<Self> {
        Arc::new(DecodeSlot {
            state: Mutex::new(DecodeState {
                done: false,
                status: 0,
                image: ptr::null_mut(),
            }),
            cv: Condvar::new(),
        })
    }
}

extern "C" fn decode_output_callback(
    _refcon: *mut core::ffi::c_void,
    source_frame_ref_con: *mut core::ffi::c_void,
    status: OSStatus,
    _info_flags: u32,
    image_buffer: CVImageBufferRef,
    _pts: CMTime,
    _duration: CMTime,
) {
    if source_frame_ref_con.is_null() {
        return;
    }
    // SAFETY: the decoder keeps the Arc alive until the callback is done.
    let slot = unsafe { &*(source_frame_ref_con as *const DecodeSlot) };
    let mut st = match slot.state.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    st.done = true;
    st.status = status;
    if status == 0 && !image_buffer.is_null() {
        unsafe { CFRetain(image_buffer as CFTypeRef) };
        st.image = image_buffer;
    }
    drop(st);
    slot.cv.notify_all();
}

struct DecoderSession {
    session: VTDecompressionSessionRef,
    format_desc: CMFormatDescriptionRef,
    param_sets: ParamSets,
    slot: Arc<DecodeSlot>,
}

// VTDecompressionSessionRef and CMFormatDescriptionRef are only used from the
// decoder thread (the trait is Send, not Sync).
unsafe impl Send for DecoderSession {}

impl Drop for DecoderSession {
    fn drop(&mut self) {
        unsafe {
            if !self.session.is_null() {
                VTDecompressionSessionWaitForAsynchronousFrames(self.session);
                VTDecompressionSessionInvalidate(self.session);
                CFRelease(self.session as CFTypeRef);
            }
            if !self.format_desc.is_null() {
                CFRelease(self.format_desc as CFTypeRef);
            }
        }
    }
}

/// VideoToolbox hardware decoder implementing [`sr_core::VideoDecoder`].
///
/// # Examples
///
/// ```no_run
/// use sr_codec_apple::VtDecoder;
/// use sr_core::VideoDecoder;
/// let mut dec = VtDecoder::new();
/// assert!(dec.caps().hardware);
/// ```
pub struct VtDecoder {
    config: Option<DecoderConfig>,
    session: Option<DecoderSession>,
    /// Reusable AVCC input buffer.
    avcc_buf: Vec<u8>,
    /// Color information of the decoded stream.
    color: sr_core::ColorInfo,
}

impl VtDecoder {
    /// Create an unconfigured decoder.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_codec_apple::VtDecoder;
    /// let dec = VtDecoder::new();
    /// ```
    pub fn new() -> Self {
        VtDecoder {
            config: None,
            session: None,
            avcc_buf: Vec::new(),
            color: sr_core::ColorInfo::default(),
        }
    }

    /// CoreMedia has no function that reads AV1's sequence header.
    fn make_av1_description(
        header: &SequenceHeader,
        config_record: &[u8],
    ) -> Result<CMFormatDescriptionRef> {
        let size = header.size;
        let mut fmt: CMFormatDescriptionRef = ptr::null_mut();
        let status = unsafe {
            let key = CFStringCreateWithCString(ptr::null(), c"av1C".as_ptr(), STRING_UTF8);
            let record = CFDataCreate(
                ptr::null(),
                config_record.as_ptr(),
                config_record.len() as isize,
            );
            if key.is_null() || record.is_null() {
                return Err(Error::platform("no memory for the AV1 description"));
            }
            let mut atoms = Dict::new();
            atoms.set_raw(key, record);
            CFRelease(key);
            CFRelease(record);
            let mut extensions = Dict::new();
            extensions.set_raw(
                kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms,
                atoms.as_ref() as CFTypeRef,
            );
            // Other than with the older codecs, VideoToolbox does not look into
            // the stream for the colors. It would take those of BT.709.
            let [primaries, transfer, matrix] = header.color.map(i32::from);
            for (key, number, name) in [
                (
                    kCMFormatDescriptionExtension_ColorPrimaries,
                    primaries,
                    CVColorPrimariesGetStringForIntegerCodePoint(primaries),
                ),
                (
                    kCMFormatDescriptionExtension_TransferFunction,
                    transfer,
                    CVTransferFunctionGetStringForIntegerCodePoint(transfer),
                ),
                (
                    kCMFormatDescriptionExtension_YCbCrMatrix,
                    matrix,
                    CVYCbCrMatrixGetStringForIntegerCodePoint(matrix),
                ),
            ] {
                if number != UNKNOWN_COLOR && !name.is_null() {
                    extensions.set_raw(key, name as CFTypeRef);
                }
            }
            if header.full_range {
                let yes = kCFBooleanTrue as CFTypeRef;
                extensions.set_raw(kCMFormatDescriptionExtension_FullRangeVideo, yes);
            }
            CMVideoFormatDescriptionCreate(
                ptr::null(),
                CODEC_TYPE_AV1,
                size.width as i32,
                size.height as i32,
                extensions.as_ref(),
                &mut fmt,
            )
        };
        if status != 0 || fmt.is_null() {
            return Err(status_err("CMVideoFormatDescriptionCreate", status));
        }
        Ok(fmt)
    }

    fn make_format_description(codec: Codec, ps: &ParamSets) -> Result<CMFormatDescriptionRef> {
        // Build the ordered list into fixed-size arrays (max 3 sets) to avoid
        // a per-call heap allocation.
        let mut ptrs: [*const u8; 3] = [ptr::null(); 3];
        let mut sizes: [usize; 3] = [0; 3];
        let mut n = 0usize;
        match codec {
            Codec::H264 => {
                if let Some(s) = &ps.sps {
                    ptrs[n] = s.as_ptr();
                    sizes[n] = s.len();
                    n += 1;
                }
                if let Some(p) = &ps.pps {
                    ptrs[n] = p.as_ptr();
                    sizes[n] = p.len();
                    n += 1;
                }
            }
            Codec::Hevc => {
                if let Some(v) = &ps.vps {
                    ptrs[n] = v.as_ptr();
                    sizes[n] = v.len();
                    n += 1;
                }
                if let Some(s) = &ps.sps {
                    ptrs[n] = s.as_ptr();
                    sizes[n] = s.len();
                    n += 1;
                }
                if let Some(p) = &ps.pps {
                    ptrs[n] = p.as_ptr();
                    sizes[n] = p.len();
                    n += 1;
                }
            }
            Codec::Av1 => {
                let record = ps.sps.as_deref().unwrap_or_default();
                let header = record.get(4..).and_then(SequenceHeader::find);
                let header = header.ok_or_else(|| Error::invalid_argument("no AV1 header"))?;
                return Self::make_av1_description(&header, record);
            }
        }
        if n == 0 {
            return Err(Error::invalid_argument(
                "no parameter sets for format description",
            ));
        }
        let mut fmt: CMFormatDescriptionRef = ptr::null_mut();
        let status = unsafe {
            match codec {
                Codec::H264 => CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    ptr::null(),
                    n,
                    ptrs.as_ptr(),
                    sizes.as_ptr(),
                    annexb::AVCC_NALU_LEN_SIZE as i32,
                    &mut fmt,
                ),
                Codec::Hevc => CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                    ptr::null(),
                    n,
                    ptrs.as_ptr(),
                    sizes.as_ptr(),
                    annexb::AVCC_NALU_LEN_SIZE as i32,
                    ptr::null(),
                    &mut fmt,
                ),
                // Dealt with above.
                Codec::Av1 => 0,
            }
        };
        if status != 0 || fmt.is_null() {
            return Err(status_err(
                "CMVideoFormatDescriptionCreateFromParameterSets",
                status,
            ));
        }
        Ok(fmt)
    }

    fn create_session(
        fmt: CMFormatDescriptionRef,
        pixel_format: PixelFormat,
    ) -> Result<VTDecompressionSessionRef> {
        let cb = VTDecompressionOutputCallbackRecord {
            output_callback: Some(decode_output_callback),
            output_ref_con: ptr::null_mut(),
        };
        // Try the requested output format, then fall back to NV12. Fixed-size
        // attempt list avoids a per-call heap allocation.
        let primary = cv_pixel_format(pixel_format);
        let mut attempts = [primary; 2];
        let mut n = 1usize;
        if primary != PIXEL_FORMAT_420V {
            attempts[n] = PIXEL_FORMAT_420V;
            n += 1;
        }
        let mut last_status: OSStatus = -1;
        for cv_fmt in &attempts[..n] {
            let mut attrs = Dict::new();
            attrs.set_i32(unsafe { kCVPixelBufferPixelFormatTypeKey }, *cv_fmt as i32);
            let io = Dict::new();
            attrs.set_raw(
                unsafe { kCVPixelBufferIOSurfacePropertiesKey },
                io.as_ref() as CFTypeRef,
            );
            attrs.set_bool(unsafe { kCVPixelBufferMetalCompatibilityKey }, true);
            let mut session: VTDecompressionSessionRef = ptr::null_mut();
            let status = unsafe {
                VTDecompressionSessionCreate(
                    ptr::null(),
                    fmt,
                    ptr::null(),
                    attrs.as_ref(),
                    &cb,
                    &mut session,
                )
            };
            if status == 0 && !session.is_null() {
                unsafe {
                    VTSessionSetProperty(
                        session,
                        kVTDecompressionPropertyKey_RealTime,
                        kCFBooleanTrue as CFTypeRef,
                    );
                }
                return Ok(session);
            }
            last_status = status;
        }
        Err(status_err("VTDecompressionSessionCreate", last_status))
    }

    fn rebuild(&mut self, codec: Codec, ps: ParamSets, pixel_format: PixelFormat) -> Result<()> {
        let fmt = Self::make_format_description(codec, &ps)?;
        let slot = DecodeSlot::new();
        let session = match Self::create_session(fmt, pixel_format) {
            Ok(v) => v,
            Err(e) => {
                unsafe { CFRelease(fmt as CFTypeRef) };
                return Err(e);
            }
        };
        // Replace the old session only after the new one exists.
        self.session = Some(DecoderSession {
            session,
            format_desc: fmt,
            param_sets: ps,
            slot,
        });
        Ok(())
    }

    fn decode_inner(&mut self, data: &[u8], pts_us: u64) -> Result<Option<DecodedFrame>> {
        let (codec, pixel_format) = {
            let c = self
                .config
                .as_ref()
                .ok_or_else(|| Error::invalid_state("decoder not configured"))?;
            (c.codec, c.pixel_format)
        };
        if data.is_empty() {
            return Ok(None);
        }
        if data.len() > MAX_INPUT_BYTES {
            return Err(Error::invalid_argument("input exceeds MAX_INPUT_BYTES"));
        }

        // Handle parameter sets (keyframes repeat them; they may change on a
        // mid-stream resolution/profile change). Avoid cloning the (possibly
        // large) param sets on every P-frame by first checking whether this
        // access unit even contains any.
        if codec == Codec::Av1 {
            if let Some(header) = SequenceHeader::find(data) {
                // Ten bits stay ten. Making eight of them would take as long
                // again as the decoding.
                let pixel_format = match pixel_format {
                    PixelFormat::Nv12 if header.bit_depth > 8 => PixelFormat::P010,
                    other => other,
                };
                let sets = ParamSets {
                    sps: Some(header.config_record()),
                    ..ParamSets::default()
                };
                if self.session.as_ref().is_none_or(|s| s.param_sets != sets) {
                    self.rebuild(codec, sets, pixel_format)?;
                }
            }
        } else if annexb::NaluIter::new(data).any(|n| annexb::is_param_set(codec, n)) {
            let mut merged = self
                .session
                .as_ref()
                .map(|s| s.param_sets.clone())
                .unwrap_or_default();
            let saw_ps = merged.absorb_annexb(codec, data);
            if saw_ps {
                let changed = self
                    .session
                    .as_ref()
                    .map(|s| s.param_sets != merged)
                    .unwrap_or(true);
                if changed && merged.is_complete(codec) {
                    self.rebuild(codec, merged, pixel_format)?;
                }
            }
        }
        if self.session.is_none() {
            // Still waiting for a keyframe with parameter sets.
            return Ok(None);
        }

        self.avcc_buf.clear();
        self.avcc_buf.reserve(data.len());
        if codec == Codec::Av1 {
            // The units are the same in every container.
            self.avcc_buf.extend_from_slice(data);
        } else {
            // Annex-B -> AVCC (parameter sets and AUD are carried by the format
            // description, not the sample).
            let summary = annexb::annexb_to_avcc(codec, data, false, &mut self.avcc_buf)?;
            if summary.nalu_count == 0 || !summary.has_vcl {
                return Ok(None);
            }
        }

        let session = match self.session.as_ref() {
            Some(s) => s,
            None => return Err(Error::invalid_state("decoder session lost")),
        };
        let fmt = session.format_desc;
        let session_ref = session.session;
        let slot = session.slot.clone();
        let payload_len = self.avcc_buf.len();

        // Block buffer refers to our reusable buffer (no copy); the sample
        // buffer is decoded synchronously before we touch the buffer again.
        let mut block: CMBlockBufferRef = ptr::null_mut();
        let status = unsafe {
            CMBlockBufferCreateWithMemoryBlock(
                ptr::null(),
                self.avcc_buf.as_mut_ptr() as *mut core::ffi::c_void,
                payload_len,
                kCFAllocatorNull,
                ptr::null(),
                0,
                payload_len,
                BLOCK_BUFFER_ASSURE_MEMORY_NOW,
                &mut block,
            )
        };
        if status != 0 || block.is_null() {
            return Err(status_err("CMBlockBufferCreateWithMemoryBlock", status));
        }

        let timing = CMSampleTimingInfo {
            duration: CMTime::invalid(),
            presentation_time_stamp: CMTime::valid_us(pts_us),
            decode_time_stamp: CMTime::invalid(),
        };
        let sample_size = payload_len;
        let mut sample: CMSampleBufferRef = ptr::null_mut();
        let status = unsafe {
            CMSampleBufferCreateReady(
                ptr::null(),
                block,
                fmt,
                1,
                1,
                &timing,
                1,
                &sample_size,
                &mut sample,
            )
        };
        unsafe { CFRelease(block as CFTypeRef) };
        if status != 0 || sample.is_null() {
            return Err(status_err("CMSampleBufferCreateReady", status));
        }

        // Reset the slot for this frame.
        {
            let mut st = match slot.state.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            if !st.image.is_null() {
                unsafe { CFRelease(st.image as CFTypeRef) };
            }
            st.done = false;
            st.status = 0;
            st.image = ptr::null_mut();
        }

        let slot_ptr = Arc::as_ptr(&slot) as *mut core::ffi::c_void;
        let mut info_flags: u32 = 0;
        let status = unsafe {
            VTDecompressionSessionDecodeFrame(session_ref, sample, 0, slot_ptr, &mut info_flags)
        };
        unsafe { CFRelease(sample as CFTypeRef) };
        if status != 0 {
            // Reset the slot so a stale callback cannot leak into the next call.
            self.drain_slot(&slot);
            return Err(status_err("VTDecompressionSessionDecodeFrame", status));
        }

        // Wait for the output callback (normally already done for synchronous
        // decode).
        let deadline = Instant::now() + WAIT_TIMEOUT;
        let (done, cb_status, image) = {
            let mut st = match slot.state.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            loop {
                if st.done {
                    break (true, st.status, st.image);
                }
                let now = Instant::now();
                if now >= deadline {
                    break (false, st.status, st.image);
                }
                let (guard, _) = match slot.cv.wait_timeout(st, deadline - now) {
                    Ok(r) => r,
                    Err(p) => {
                        let (g, t) = p.into_inner();
                        (g, t)
                    }
                };
                st = guard;
            }
        };
        if !done && image.is_null() {
            return Err(Error::Timeout);
        }
        if cb_status != 0 {
            if !image.is_null() {
                unsafe { CFRelease(image as CFTypeRef) };
            }
            // Clear the slot pointer so drop does not double-release.
            self.take_image(&slot);
            return Err(status_err("decode callback", cb_status));
        }
        if image.is_null() {
            return Ok(None);
        }
        // Take ownership of the retained image buffer.
        self.take_image(&slot);
        let pb = image as CVPixelBufferRef;
        let result = unsafe { Self::wrap_decoded(pb, pts_us) };
        unsafe { CFRelease(pb as CFTypeRef) };
        result
    }

    fn drain_slot(&self, slot: &DecodeSlot) {
        let mut st = match slot.state.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if !st.image.is_null() {
            unsafe { CFRelease(st.image as CFTypeRef) };
            st.image = ptr::null_mut();
        }
    }

    fn take_image(&self, slot: &DecodeSlot) {
        let mut st = match slot.state.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        st.image = ptr::null_mut();
    }

    unsafe fn wrap_decoded(pb: CVPixelBufferRef, pts_us: u64) -> Result<Option<DecodedFrame>> {
        let iosurface = unsafe { CVPixelBufferGetIOSurface(pb) };
        if iosurface.is_null() {
            return Err(Error::platform("decoded CVPixelBuffer has no IOSurface"));
        }
        let width = unsafe { CVPixelBufferGetWidth(pb) } as u32;
        let height = unsafe { CVPixelBufferGetHeight(pb) } as u32;
        if width == 0 || height == 0 || width > 8192 || height > 8192 {
            return Err(Error::platform("decoded dimensions out of range"));
        }
        let cv_fmt = unsafe { CVPixelBufferGetPixelFormatType(pb) };
        let format = pixel_format_from_cv(cv_fmt).ok_or_else(|| {
            Error::platform(format!("unexpected decoded pixel format {cv_fmt:#x}"))
        })?;
        let surface = unsafe { NativeSurface::from_iosurface(iosurface, width, height, format) }
            .ok_or_else(|| Error::platform("failed to wrap decoded IOSurface"))?;
        Ok(Some(DecodedFrame::new(
            0,
            pts_us,
            Resolution::new(width, height),
            format,
            surface,
        )))
    }
}

impl Default for VtDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl VtDecoder {
    /// Current color information of the decoded stream.
    pub fn color(&self) -> sr_core::ColorInfo {
        self.color
    }

    /// Set the color information (primaries / transfer / matrix) expected for
    /// the decoded stream.
    pub fn set_color(&mut self, color: sr_core::ColorInfo) {
        self.color = color;
    }
}

impl VideoDecoder for VtDecoder {
    fn caps(&self) -> DecoderCaps {
        decoder_caps()
    }

    fn configure(&mut self, config: &DecoderConfig) -> Result<()> {
        if config.width == 0 || config.height == 0 {
            return Err(Error::invalid_argument(
                "decoder width/height must be non-zero",
            ));
        }
        if config.width > 8192 || config.height > 8192 {
            return Err(Error::invalid_argument("decoder dimensions exceed maximum"));
        }
        // Drop any running session; a new one is created when parameter sets
        // arrive in the stream.
        self.session = None;
        self.avcc_buf.clear();
        self.config = Some(config.clone());
        Ok(())
    }

    fn decode(&mut self, data: &[u8], pts_us: u64) -> Result<Option<DecodedFrame>> {
        self.decode_inner(data, pts_us)
    }

    fn flush(&mut self) -> Result<()> {
        if let Some(s) = &self.session {
            let status = unsafe { VTDecompressionSessionWaitForAsynchronousFrames(s.session) };
            if status != 0 {
                return Err(status_err(
                    "VTDecompressionSessionWaitForAsynchronousFrames",
                    status,
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_caps_sane() {
        let c = decoder_caps();
        assert!(c.supports_codec(sr_core::Codec::H264));
        assert!(c.hardware);
        assert!(c.zero_copy);
    }

    #[test]
    fn max_input_bytes_constant() {
        const { assert!(MAX_INPUT_BYTES >= 1024 * 1024) };
    }

    #[test]
    fn decode_before_configure_returns_error() {
        let mut d = VtDecoder::new();
        let r = d.decode(&[0u8; 4], 0);
        assert!(r.is_err());
    }

    #[test]
    fn configure_zero_dimensions_is_invalid() {
        let mut d = VtDecoder::new();
        let cfg = DecoderConfig {
            codec: sr_core::Codec::H264,
            width: 0,
            height: 64,
            fps: 30,
            pixel_format: sr_core::PixelFormat::Nv12,
        };
        assert!(d.configure(&cfg).is_err());
    }

    #[test]
    fn configure_oversized_dimensions_is_invalid() {
        let mut d = VtDecoder::new();
        let cfg = DecoderConfig {
            codec: sr_core::Codec::H264,
            width: 10000,
            height: 64,
            fps: 30,
            pixel_format: sr_core::PixelFormat::Nv12,
        };
        assert!(d.configure(&cfg).is_err());
    }

    #[test]
    fn decode_empty_input_returns_none() {
        let mut d = VtDecoder::new();
        let cfg = DecoderConfig {
            codec: sr_core::Codec::H264,
            width: 64,
            height: 64,
            fps: 30,
            pixel_format: sr_core::PixelFormat::Nv12,
        };
        d.configure(&cfg).unwrap();
        assert!(d.decode(&[], 0).unwrap().is_none());
    }

    #[test]
    fn decode_oversized_input_is_rejected() {
        let mut d = VtDecoder::new();
        let cfg = DecoderConfig {
            codec: sr_core::Codec::H264,
            width: 64,
            height: 64,
            fps: 30,
            pixel_format: sr_core::PixelFormat::Nv12,
        };
        d.configure(&cfg).unwrap();
        let big = vec![0u8; crate::MAX_INPUT_BYTES + 1];
        assert!(d.decode(&big, 0).is_err());
    }

    #[link(name = "CoreMedia", kind = "framework")]
    extern "C" {
        fn CMFormatDescriptionGetExtension(
            description: CMFormatDescriptionRef,
            key: CFStringRef,
        ) -> CFTypeRef;
        fn CFEqual(a: CFTypeRef, b: CFTypeRef) -> u8;
    }

    #[test]
    fn colors_of_av1_are_passed_on() {
        // From SVT-AV1: 1280x720 with the colors that NVIDIA's encoder gives a
        // desktop, and 1920x1080 without any.
        let desktop = [
            0x0A, 0x0F, 0x02, 0x00, 0x00, 0x2D, 0x6A, 0x67, 0xFD, 0x9E, 0x35, 0x7C, 0xC8, 0x08,
            0x68, 0x28, 0x20,
        ];
        let silent = [
            0x0A, 0x0C, 0x02, 0x00, 0x00, 0x4A, 0x95, 0x5D, 0xFE, 0x1B, 0x89, 0x5F, 0x20, 0x08,
        ];
        let colors = |unit: &[u8]| {
            let header = SequenceHeader::find(unit).expect("a header");
            let fmt = VtDecoder::make_av1_description(&header, &header.config_record()).unwrap();
            // SAFETY: the description lives until the end, and the strings
            // compared to are constants.
            unsafe {
                let same = |key, value: CFStringRef| {
                    let found = CMFormatDescriptionGetExtension(fmt, key);
                    !found.is_null() && CFEqual(found, value as CFTypeRef) != 0
                };
                let found = [
                    same(
                        kCMFormatDescriptionExtension_ColorPrimaries,
                        kCVImageBufferColorPrimaries_ITU_R_709_2,
                    ),
                    same(
                        kCMFormatDescriptionExtension_TransferFunction,
                        kCVImageBufferTransferFunction_sRGB,
                    ),
                    same(
                        kCMFormatDescriptionExtension_YCbCrMatrix,
                        CVYCbCrMatrixGetStringForIntegerCodePoint(5),
                    ),
                ];
                CFRelease(fmt as CFTypeRef);
                found
            }
        };
        assert_eq!(colors(&desktop), [true; 3]);
        assert_eq!(colors(&silent), [false; 3]);
    }

    #[test]
    fn color_defaults_to_sdr_and_round_trips() {
        let mut d = VtDecoder::new();
        assert_eq!(d.color(), sr_core::ColorInfo::SDR);
        d.set_color(sr_core::ColorInfo::HDR10);
        assert_eq!(d.color(), sr_core::ColorInfo::HDR10);
        d.set_color(sr_core::ColorInfo::HLG);
        assert_eq!(d.color(), sr_core::ColorInfo::HLG);
    }

    #[test]
    fn flush_before_configure_is_ok() {
        let mut d = VtDecoder::new();
        assert!(d.flush().is_ok());
    }

    #[test]
    fn oversized_input_is_rejected() {
        let mut d = VtDecoder::new();
        let cfg = DecoderConfig {
            codec: sr_core::Codec::H264,
            width: 64,
            height: 64,
            fps: 30,
            pixel_format: sr_core::PixelFormat::Nv12,
        };
        let _ = d.configure(&cfg);
        let big = vec![0u8; MAX_INPUT_BYTES + 1];
        let _ = d.decode(&big, 0);
    }
}
