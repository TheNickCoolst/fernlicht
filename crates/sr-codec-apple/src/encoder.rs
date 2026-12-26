//! VideoToolbox encoder (`VTCompressionSession`) — macOS only.
//!
//! # Safety
//!
//! This module wraps VideoToolbox / CoreMedia / CoreVideo / CoreFoundation FFI.
//! Every `unsafe` block either calls an Apple framework function with arguments
//! that are valid for the duration of the call (checked for null where the
//! framework can fail), retains/releases CoreFoundation objects following the
//! create-rule, or dereferences a pointer handed back by a framework callback
//! (the encoder keeps the owning `Arc` alive until that callback returns).
//! No pointer is dereferenced after its owning object has been released.

use std::mem;
use std::ptr;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use sr_core::{
    CapturedFrame, Codec, EncodedFrame, EncoderCaps, EncoderConfig, Error, NativeSurface,
    PixelFormat, Result, VideoEncoder,
};

use crate::annexb::{self, ParamSets};
use crate::cf::*;

const WAIT_TIMEOUT: Duration = Duration::from_millis(250);

/// VideoToolbox pixel format for a SuperRemote pixel format.
pub(crate) fn cv_pixel_format(pf: PixelFormat) -> u32 {
    match pf {
        PixelFormat::Bgra8 => PIXEL_FORMAT_BGRA,
        PixelFormat::Nv12 => PIXEL_FORMAT_420V,
        PixelFormat::P010 => PIXEL_FORMAT_X420,
    }
}

/// SuperRemote pixel format for a VideoToolbox pixel format.
pub(crate) fn pixel_format_from_cv(fmt: u32) -> Option<PixelFormat> {
    match fmt {
        PIXEL_FORMAT_BGRA => Some(PixelFormat::Bgra8),
        PIXEL_FORMAT_420V | PIXEL_FORMAT_420F => Some(PixelFormat::Nv12),
        PIXEL_FORMAT_X420 | PIXEL_FORMAT_XF20 => Some(PixelFormat::P010),
        _ => None,
    }
}

/// Encoder capabilities of the VideoToolbox backend.
///
/// # Examples
///
/// ```
/// use sr_codec_apple::encoder_caps;
/// let c = encoder_caps();
/// assert!(c.hardware);
/// assert!(c.supports_codec(sr_core::Codec::H264));
/// ```
pub fn encoder_caps() -> EncoderCaps {
    EncoderCaps {
        backend: "videotoolbox",
        codecs: vec![Codec::H264, Codec::Hevc],
        formats: vec![PixelFormat::Nv12, PixelFormat::Bgra8, PixelFormat::P010],
        hardware: true,
        dynamic_bitrate: true,
        dynamic_fps: true,
        forced_keyframes: true,
        max_width: 8192,
        max_height: 8192,
        max_fps: 120,
    }
}

/// A pooled output buffer: `Bytes::from_owner` hands it out zero-copy and the
/// drop returns the allocation to the encoder's pool, so steady-state encoding
/// does not allocate per frame.
struct PoolBuf {
    vec: Vec<u8>,
    pool: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl AsRef<[u8]> for PoolBuf {
    fn as_ref(&self) -> &[u8] {
        &self.vec
    }
}

impl Drop for PoolBuf {
    fn drop(&mut self) {
        if let Ok(mut pool) = self.pool.lock() {
            // Keep at most 2 pooled buffers of at most 4 MiB each to bound
            // steady-state memory while still avoiding per-frame allocations.
            if pool.len() < 2 && self.vec.capacity() <= 4 * 1024 * 1024 {
                pool.push(mem::take(&mut self.vec));
            }
        }
    }
}

struct EncodeSlot {
    state: Mutex<EncodeState>,
    cv: Condvar,
}

struct EncodeState {
    done: bool,
    status: OSStatus,
    sample: *mut core::ffi::c_void,
}

// The sample buffer handle is only touched while the mutex is held.
unsafe impl Send for EncodeState {}

impl EncodeSlot {
    fn new() -> Arc<Self> {
        Arc::new(EncodeSlot {
            state: Mutex::new(EncodeState {
                done: false,
                status: 0,
                sample: ptr::null_mut(),
            }),
            cv: Condvar::new(),
        })
    }
}

extern "C" fn encode_output_callback(
    _refcon: *mut core::ffi::c_void,
    source_frame_ref_con: *mut core::ffi::c_void,
    status: OSStatus,
    _info_flags: u32,
    sample_buffer: CMSampleBufferRef,
) {
    if source_frame_ref_con.is_null() {
        return;
    }
    // SAFETY: the encoder keeps the Arc alive until the callback is done.
    let slot = unsafe { &*(source_frame_ref_con as *const EncodeSlot) };
    let mut st = match slot.state.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    st.done = true;
    st.status = status;
    if status == 0 && !sample_buffer.is_null() {
        unsafe { CFRetain(sample_buffer as CFTypeRef) };
        st.sample = sample_buffer;
    }
    drop(st);
    slot.cv.notify_all();
}

struct EncoderSession {
    session: VTCompressionSessionRef,
    width: u32,
    height: u32,
    codec: Codec,
    /// Reused CVPixelBuffer for CPU input.
    cpu_pixel_buffer: Option<(CVPixelBufferRef, u32, u32, PixelFormat)>,
    /// Cached attributes for zero-copy IOSurface pixel buffers (avoids a
    /// per-frame Dict allocation).
    iosurface_attrs: Dict,
}

// VTCompressionSessionRef and CVPixelBufferRef are only used from the encoder
// thread (the trait is Send, not Sync).
unsafe impl Send for EncoderSession {}

impl Drop for EncoderSession {
    fn drop(&mut self) {
        unsafe {
            if !self.session.is_null() {
                VTCompressionSessionCompleteFrames(self.session, CMTime::invalid());
                VTCompressionSessionInvalidate(self.session);
                CFRelease(self.session as CFTypeRef);
            }
            if let Some((pb, _, _, _)) = self.cpu_pixel_buffer.take() {
                if !pb.is_null() {
                    CFRelease(pb as CFTypeRef);
                }
            }
        }
    }
}

/// VideoToolbox hardware encoder implementing [`sr_core::VideoEncoder`].
///
/// # Examples
///
/// ```no_run
/// use sr_codec_apple::VtEncoder;
/// use sr_core::VideoEncoder;
/// let mut enc = VtEncoder::new();
/// assert!(enc.caps().hardware);
/// ```
pub struct VtEncoder {
    config: Option<EncoderConfig>,
    session: Option<EncoderSession>,
    frame_id: u32,
    first_frame: bool,
    last_keyframe_pts_us: Option<u64>,
    /// Long-Term Reference frames enabled.
    ltr_enabled: bool,
    /// Token reported by the most recently encoded LTR frame (if any).
    last_ltr_token: Option<i64>,
    /// Color information of the encoded stream (SDR by default; set for HDR).
    color: sr_core::ColorInfo,
    /// Tokens the host has confirmed received by the remote; sent on next encode.
    pending_ack_ltr: Vec<i64>,
    /// Request a refresh frame on the next encode (reference-frame invalidation).
    force_ltr_refresh: bool,
    pool: Arc<Mutex<Vec<Vec<u8>>>>,
    /// Slots whose callback did not arrive before the wait timeout; kept alive
    /// until the callback completes and reclaimed on the next encode.
    pending: Vec<Arc<EncodeSlot>>,
    /// Reusable property dictionary for per-frame encode options (force keyframe,
    /// LTR ack/refresh). Avoids a heap allocation on every frame.
    encode_props: Dict,
    /// Prebuilt dictionary for the common force-keyframe-only case, avoiding
    /// per-frame mutation.
    force_keyframe_props: Dict,
    /// Whether `encode_props` currently holds any per-frame options, so stale
    /// keys are only removed when needed (avoids C calls on the common P-frame
    /// path).
    encode_props_used: bool,
    /// Reusable scratch buffer for LTR acknowledgement CFNumbers.
    ltr_ack_values: Vec<CFTypeRef>,
}

impl VtEncoder {
    /// Create an unconfigured encoder.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_codec_apple::VtEncoder;
    /// let enc = VtEncoder::new();
    /// assert!(!enc.ltr_enabled());
    /// ```
    pub fn new() -> Self {
        let mut force_keyframe_props = Dict::new();
        force_keyframe_props.set_bool(unsafe { kVTEncodeFrameOptionKey_ForceKeyFrame }, true);
        VtEncoder {
            config: None,
            session: None,
            frame_id: 0,
            first_frame: true,
            last_keyframe_pts_us: None,
            ltr_enabled: false,
            last_ltr_token: None,
            color: sr_core::ColorInfo::default(),
            pending_ack_ltr: Vec::new(),
            force_ltr_refresh: false,
            pool: Arc::new(Mutex::new(Vec::new())),
            pending: Vec::new(),
            encode_props: Dict::new(),
            force_keyframe_props,
            encode_props_used: false,
            ltr_ack_values: Vec::new(),
        }
    }

    fn build_source_attrs(pixel_format: PixelFormat) -> Dict {
        let mut attrs = Dict::new();
        attrs.set_i32(
            unsafe { kCVPixelBufferPixelFormatTypeKey },
            cv_pixel_format(pixel_format) as i32,
        );
        let io = Dict::new();
        attrs.set_raw(
            unsafe { kCVPixelBufferIOSurfacePropertiesKey },
            io.as_ref() as CFTypeRef,
        );
        attrs.set_bool(unsafe { kCVPixelBufferMetalCompatibilityKey }, true);
        attrs
    }

    fn create_session(
        config: &EncoderConfig,
        codec_type: u32,
        source_attrs: &Dict,
    ) -> Result<VTCompressionSessionRef> {
        // Fallback chain: low latency + required HW, then low latency only,
        // then plain (only reachable if the first two are refused).
        // Small fixed set of (low_latency, require_hw) attempts; no heap alloc.
        let mut attempts = [(false, false); 3];
        let mut n = 0usize;
        if config.low_latency {
            attempts[n] = (true, true);
            n += 1;
            attempts[n] = (true, false);
            n += 1;
        } else {
            attempts[n] = (false, true);
            n += 1;
        }
        attempts[n] = (false, false);
        n += 1;

        let mut last_status: OSStatus = -1;
        for (low_latency, require_hw) in &attempts[..n] {
            let mut spec = Dict::new();
            if *low_latency {
                spec.set_bool(
                    unsafe { kVTVideoEncoderSpecification_EnableLowLatencyRateControl },
                    true,
                );
            }
            if *require_hw {
                spec.set_bool(
                    unsafe { kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder },
                    true,
                );
            }
            let mut session: VTCompressionSessionRef = ptr::null_mut();
            let status = unsafe {
                VTCompressionSessionCreate(
                    ptr::null(),
                    config.width as i32,
                    config.height as i32,
                    codec_type,
                    spec.as_ref(),
                    source_attrs.as_ref(),
                    ptr::null(),
                    Some(encode_output_callback),
                    ptr::null_mut(),
                    &mut session,
                )
            };
            if status == 0 && !session.is_null() {
                return Ok(session);
            }
            last_status = status;
        }
        Err(status_err("VTCompressionSessionCreate", last_status))
    }

    fn set_prop(session: VTCompressionSessionRef, key: CFStringRef, value: CFTypeRef) {
        let status = unsafe { VTSessionSetProperty(session, key, value) };
        if status != 0 {}
    }

    fn set_bitrate_prop(session: VTCompressionSessionRef, codec: Codec, kbps: u32) {
        unsafe {
            // AverageBitRate is a plain CFNumber, not a dict.
            let avg_key = kVTCompressionPropertyKey_AverageBitRate;
            let n = CFNumberCreate(
                ptr::null(),
                4, // kCFNumberSInt64Type
                (&(kbps as i64 * 1000) as *const i64).cast(),
            );
            if !n.is_null() {
                VTSessionSetProperty(session, avg_key, n as CFTypeRef);
                CFRelease(n as CFTypeRef);
            }

            // Hard 1-second data cap. VideoToolbox rejects it for HEVC.
            if codec == Codec::H264 {
                let bytes = CFNumberCreate(
                    ptr::null(),
                    13, // kCFNumberDoubleType
                    (&((kbps as f64 * 1000.0 / 8.0) * 1.5) as *const f64).cast(),
                );
                let one = CFNumberCreate(ptr::null(), 13, (&1.0f64 as *const f64).cast());
                if !bytes.is_null() && !one.is_null() {
                    let vals: [CFTypeRef; 2] = [bytes as CFTypeRef, one as CFTypeRef];
                    let arr = CFArrayCreate(ptr::null(), vals.as_ptr(), 2, &kCFTypeArrayCallBacks);
                    if !arr.is_null() {
                        VTSessionSetProperty(
                            session,
                            kVTCompressionPropertyKey_DataRateLimits,
                            arr,
                        );
                        CFRelease(arr);
                    }
                }
                if !bytes.is_null() {
                    CFRelease(bytes as CFTypeRef);
                }
                if !one.is_null() {
                    CFRelease(one as CFTypeRef);
                }
            }
        }
    }

    fn build_cpu_pixel_buffer(
        &mut self,
        width: u32,
        height: u32,
        format: PixelFormat,
    ) -> Result<CVPixelBufferRef> {
        let sess = self
            .session
            .as_mut()
            .ok_or_else(|| Error::invalid_state("encoder not configured"))?;
        if let Some((pb, w, h, f)) = sess.cpu_pixel_buffer {
            if w == width && h == height && f == format {
                return Ok(pb);
            }
        }
        if let Some((old, _, _, _)) = sess.cpu_pixel_buffer.take() {
            unsafe { CFRelease(old as CFTypeRef) };
        }
        let mut attrs = Self::build_source_attrs(format);
        attrs.set_i32(unsafe { kCVPixelBufferWidthKey }, width as i32);
        attrs.set_i32(unsafe { kCVPixelBufferHeightKey }, height as i32);
        let mut pb: CVPixelBufferRef = ptr::null_mut();
        let status = unsafe {
            CVPixelBufferCreate(
                ptr::null(),
                width as usize,
                height as usize,
                cv_pixel_format(format),
                attrs.as_ref(),
                &mut pb,
            )
        };
        if status != 0 || pb.is_null() {
            return Err(status_err("CVPixelBufferCreate", status));
        }
        sess.cpu_pixel_buffer = Some((pb, width, height, format));
        Ok(pb)
    }

    fn copy_planes_into(&self, pb: CVPixelBufferRef, frame: &CapturedFrame) -> Result<()> {
        let cpu = frame
            .surface
            .as_cpu()
            .ok_or_else(|| Error::invalid_argument("not a CPU frame"))?;
        let w = cpu.width as usize;
        let h = cpu.height as usize;
        let lock = unsafe { CVPixelBufferLockBaseAddress(pb, 0) };
        if lock != 0 {
            return Err(status_err("CVPixelBufferLockBaseAddress", lock));
        }
        let result = (|| -> Result<()> {
            match cpu.format {
                PixelFormat::Bgra8 => {
                    let src = cpu
                        .planes
                        .first()
                        .ok_or_else(|| Error::invalid_argument("missing BGRA plane"))?;
                    let dst = unsafe { CVPixelBufferGetBaseAddress(pb) } as *mut u8;
                    let dst_stride = unsafe { CVPixelBufferGetBytesPerRow(pb) };
                    if dst.is_null()
                        || src.stride < w * 4
                        || src.stride.checked_mul(h).is_none_or(|n| src.data.len() < n)
                    {
                        return Err(Error::invalid_argument("BGRA plane too small"));
                    }
                    let row = w * 4;
                    if src.stride == dst_stride {
                        unsafe {
                            ptr::copy_nonoverlapping(src.data.as_ptr(), dst, row * h);
                        }
                    } else {
                        for y in 0..h {
                            unsafe {
                                ptr::copy_nonoverlapping(
                                    src.data.as_ptr().add(y * src.stride),
                                    dst.add(y * dst_stride),
                                    row,
                                );
                            }
                        }
                    }
                }
                PixelFormat::Nv12 | PixelFormat::P010 => {
                    if cpu.planes.len() < 2 {
                        return Err(Error::invalid_argument("missing NV12/P010 plane"));
                    }
                    let y_plane = &cpu.planes[0];
                    let uv_plane = &cpu.planes[1];
                    let ch = h / 2;
                    let bpp: usize = if matches!(cpu.format, PixelFormat::P010) {
                        2
                    } else {
                        1
                    };
                    let row = w * bpp;
                    if y_plane.stride < row
                        || y_plane
                            .stride
                            .checked_mul(h)
                            .is_none_or(|n| y_plane.data.len() < n)
                    {
                        return Err(Error::invalid_argument("Y plane too small"));
                    }
                    if uv_plane.stride < row
                        || uv_plane
                            .stride
                            .checked_mul(ch)
                            .is_none_or(|n| uv_plane.data.len() < n)
                    {
                        return Err(Error::invalid_argument("UV plane too small"));
                    }
                    let dst_y = unsafe { CVPixelBufferGetBaseAddressOfPlane(pb, 0) } as *mut u8;
                    let dst_uv = unsafe { CVPixelBufferGetBaseAddressOfPlane(pb, 1) } as *mut u8;
                    let stride_y = unsafe { CVPixelBufferGetBytesPerRowOfPlane(pb, 0) };
                    let stride_uv = unsafe { CVPixelBufferGetBytesPerRowOfPlane(pb, 1) };
                    if dst_y.is_null() || dst_uv.is_null() {
                        return Err(Error::platform("CVPixelBuffer plane base address is null"));
                    }
                    if y_plane.stride == stride_y {
                        unsafe {
                            ptr::copy_nonoverlapping(y_plane.data.as_ptr(), dst_y, row * h);
                        }
                    } else {
                        for y in 0..h {
                            unsafe {
                                ptr::copy_nonoverlapping(
                                    y_plane.data.as_ptr().add(y * y_plane.stride),
                                    dst_y.add(y * stride_y),
                                    row,
                                );
                            }
                        }
                    }
                    if uv_plane.stride == stride_uv {
                        unsafe {
                            ptr::copy_nonoverlapping(uv_plane.data.as_ptr(), dst_uv, row * ch);
                        }
                    } else {
                        for y in 0..ch {
                            unsafe {
                                ptr::copy_nonoverlapping(
                                    uv_plane.data.as_ptr().add(y * uv_plane.stride),
                                    dst_uv.add(y * stride_uv),
                                    row,
                                );
                            }
                        }
                    }
                }
            }
            Ok(())
        })();
        unsafe { CVPixelBufferUnlockBaseAddress(pb, 0) };
        result
    }

    fn acquire_pool_buffer(&self) -> Vec<u8> {
        let mut pool = match self.pool.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        pool.pop().unwrap_or_default()
    }

    fn extract_param_sets(codec: Codec, fmt: CMFormatDescriptionRef) -> (ParamSets, usize) {
        let mut ps = ParamSets::default();
        let mut nal_len = annexb::AVCC_NALU_LEN_SIZE;
        if fmt.is_null() {
            return (ps, nal_len);
        }
        for i in 0..8usize {
            let mut ptr: *const u8 = ptr::null();
            let mut size: usize = 0;
            let mut count: usize = 0;
            let mut nlen: i32 = 0;
            let status = unsafe {
                match codec {
                    Codec::H264 => CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                        fmt, i, &mut ptr, &mut size, &mut count, &mut nlen,
                    ),
                    Codec::Hevc => CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                        fmt, i, &mut ptr, &mut size, &mut count, &mut nlen,
                    ),
                    Codec::Av1 => -1,
                }
            };
            if i == 0 {
                if status != 0 {
                    break;
                }
                if nlen > 0 && nlen <= 4 {
                    nal_len = nlen as usize;
                }
            }
            if status != 0 || ptr.is_null() || size == 0 {
                break;
            }
            let nalu = unsafe { std::slice::from_raw_parts(ptr, size) };
            ps.push(codec, nalu);
            if count <= i + 1 {
                break;
            }
        }
        (ps, nal_len)
    }

    fn encode_inner(
        &mut self,
        frame: &CapturedFrame,
        force_keyframe: bool,
    ) -> Result<Option<EncodedFrame>> {
        let (pixel_format, keyframe_interval_ms) = {
            let c = self
                .config
                .as_ref()
                .ok_or_else(|| Error::invalid_state("encoder not configured"))?;
            (c.pixel_format, c.keyframe_interval_ms)
        };
        let width = frame.size.width;
        let height = frame.size.height;
        let (codec, sess_w, sess_h) = {
            let s = self
                .session
                .as_ref()
                .ok_or_else(|| Error::invalid_state("encoder not configured"))?;
            (s.codec, s.width, s.height)
        };
        // IOSurface input of another size is scaled by VideoToolbox; CPU frames
        // are copied into a session-sized buffer and have to match.
        let cpu_frame = matches!(frame.surface, NativeSurface::Cpu(_));
        if cpu_frame && (width != sess_w || height != sess_h) {
            return Err(Error::invalid_argument(format!(
                "frame is {width}x{height}, encoder configured for {sess_w}x{sess_h}"
            )));
        }
        if frame.format != pixel_format {
            return Err(Error::invalid_argument(format!(
                "frame format {:?} does not match configured {:?} (configure the encoder \
                 with the capturer's actual pixel format, e.g. Bgra8 on macOS)",
                frame.format, pixel_format
            )));
        }

        // Reclaim finished slots from earlier timeouts.
        if !self.pending.is_empty() {
            self.pending.retain(|slot| match slot.state.lock() {
                Ok(g) => !g.done,
                Err(_) => false,
            });
        }

        // Build the input CVPixelBuffer: zero-copy for IOSurface, pooled copy
        // for CPU frames.
        let created_pb: Option<CVPixelBufferRef> = match &frame.surface {
            #[cfg(target_os = "macos")]
            NativeSurface::IoSurface(surface) => {
                if surface.as_ptr().is_null() {
                    return Err(Error::invalid_argument("IOSurface pointer is null"));
                }
                if surface.format() != pixel_format {
                    return Err(Error::invalid_argument(format!(
                        "IOSurface format {:?} does not match configured {:?}",
                        surface.format(),
                        pixel_format
                    )));
                }
                let attrs_ref = self
                    .session
                    .as_ref()
                    .map(|s| s.iosurface_attrs.as_ref())
                    .unwrap_or(ptr::null());
                let mut pb: CVPixelBufferRef = ptr::null_mut();
                let status = unsafe {
                    CVPixelBufferCreateWithIOSurface(
                        ptr::null(),
                        surface.as_ptr(),
                        attrs_ref,
                        &mut pb,
                    )
                };
                if status != 0 || pb.is_null() {
                    return Err(status_err("CVPixelBufferCreateWithIOSurface", status));
                }
                Some(pb)
            }
            _ => {
                let pb = self.build_cpu_pixel_buffer(width, height, frame.format)?;
                self.copy_planes_into(pb, frame)?;
                None
            }
        };

        // Safety-net keyframe at the configured interval, plus the very first
        // frame after configure.
        let interval_us = keyframe_interval_ms as u64 * 1000;
        let overdue = interval_us > 0
            && self
                .last_keyframe_pts_us
                .map(|last| frame.pts_us.saturating_sub(last) >= interval_us)
                .unwrap_or(false);
        let force = force_keyframe || self.first_frame || overdue;
        self.first_frame = false;

        // Build per-frame encode properties: forced keyframe, LTR acknowledgement
        // and LTR refresh (reference-frame invalidation). Reuse a single
        // dictionary to avoid a per-frame allocation. Only drop stale keys when
        // the previous frame actually used the dictionary.
        if self.encode_props_used {
            unsafe {
                self.encode_props
                    .remove(kVTEncodeFrameOptionKey_ForceKeyFrame);
                self.encode_props
                    .remove(kVTEncodeFrameOptionKey_AcknowledgedLTRTokens);
                self.encode_props
                    .remove(kVTEncodeFrameOptionKey_ForceLTRRefresh);
            }
        }
        // When only a forced keyframe is needed (no LTR acknowledgement or
        // refresh), use the prebuilt dictionary and avoid per-frame mutation.
        let ltr_ack_needed = self.ltr_enabled && !self.pending_ack_ltr.is_empty();
        let ltr_refresh_needed = self.ltr_enabled && self.force_ltr_refresh;
        let force_only = force && !ltr_ack_needed && !ltr_refresh_needed;

        let (props_ref, has_props): (CFDictionaryRef, bool) = if force_only {
            (self.force_keyframe_props.as_ref(), true)
        } else {
            let mut has_props = false;
            if force {
                self.encode_props
                    .set_bool(unsafe { kVTEncodeFrameOptionKey_ForceKeyFrame }, true);
                has_props = true;
            }
            if self.ltr_enabled {
                if !self.pending_ack_ltr.is_empty() {
                    self.ltr_ack_values.clear();
                    for &tok in &self.pending_ack_ltr {
                        let n =
                            unsafe { CFNumberCreate(ptr::null(), 3, (&tok as *const i64).cast()) };
                        if !n.is_null() {
                            self.ltr_ack_values.push(n as CFTypeRef);
                        }
                    }
                    if !self.ltr_ack_values.is_empty() {
                        let arr = Array::from_values(&self.ltr_ack_values);
                        self.encode_props.set_raw(
                            unsafe { kVTEncodeFrameOptionKey_AcknowledgedLTRTokens },
                            arr.as_ref(),
                        );
                        has_props = true;
                        for v in &self.ltr_ack_values {
                            unsafe { CFRelease(*v) };
                        }
                    }
                    self.pending_ack_ltr.clear();
                }
                if self.force_ltr_refresh {
                    self.encode_props
                        .set_bool(unsafe { kVTEncodeFrameOptionKey_ForceLTRRefresh }, true);
                    has_props = true;
                    self.force_ltr_refresh = false;
                }
            }
            let props_ref: CFDictionaryRef = if has_props {
                self.encode_props.as_ref()
            } else {
                core::ptr::null()
            };
            (props_ref, has_props)
        };
        self.encode_props_used = !force_only && has_props;

        let slot = EncodeSlot::new();
        let slot_ptr = Arc::as_ptr(&slot) as *mut core::ffi::c_void;
        let mut info_flags: u32 = 0;
        let session_ref = {
            let s = self
                .session
                .as_ref()
                .ok_or_else(|| Error::invalid_state("encoder not configured"))?;
            s.session
        };
        let input_pb = if let Some(pb) = created_pb {
            pb
        } else {
            // CPU path: build_cpu_pixel_buffer stored the pooled buffer in the
            // session; it must be present after a successful copy_planes_into.
            match self
                .session
                .as_ref()
                .and_then(|s| s.cpu_pixel_buffer.as_ref())
            {
                Some((pb, _, _, _)) => *pb,
                None => {
                    return Err(Error::invalid_state(
                        "encoder has no CPU pixel buffer after copy",
                    ))
                }
            }
        };
        let status = unsafe {
            VTCompressionSessionEncodeFrame(
                session_ref,
                input_pb,
                CMTime::valid_us(frame.pts_us),
                CMTime::invalid(),
                props_ref,
                slot_ptr,
                &mut info_flags,
            )
        };
        if let Some(pb) = created_pb {
            // VT retained the buffer internally.
            unsafe { CFRelease(pb as CFTypeRef) };
        }
        if status != 0 {
            return Err(status_err("VTCompressionSessionEncodeFrame", status));
        }

        // Wait on the condition variable for the output callback (no polling).
        let deadline = Instant::now() + WAIT_TIMEOUT;
        let (done, cb_status, cb_sample) = {
            let mut st = match slot.state.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            loop {
                if st.done || st.status != 0 {
                    break (st.done, st.status, st.sample);
                }
                let now = Instant::now();
                if now >= deadline {
                    break (false, st.status, st.sample);
                }
                let (guard, _timeout) = match slot.cv.wait_timeout(st, deadline - now) {
                    Ok(r) => r,
                    Err(p) => {
                        let (g, t) = p.into_inner();
                        (g, t)
                    }
                };
                st = guard;
            }
        };
        if !done && cb_sample.is_null() {
            // Callback not yet delivered: keep the slot alive for it.
            self.pending.push(slot);
            return Err(Error::Timeout);
        }
        // info_flags: kVTEncodeInfo_FrameDropped = 2
        if cb_status != 0 {
            if !cb_sample.is_null() {
                unsafe { CFRelease(cb_sample as CFTypeRef) };
            }
            return Err(status_err("encode callback", cb_status));
        }
        if info_flags & 2 != 0 || cb_sample.is_null() {
            return Ok(None);
        }
        let sample = cb_sample as CMSampleBufferRef;

        // Extract the Long-Term Reference token (if this frame became an LTR).
        if self.ltr_enabled {
            let att = unsafe {
                CMGetAttachment(
                    sample as *const _,
                    kVTSampleAttachmentKey_RequireLTRAcknowledgementToken,
                    ptr::null_mut(),
                )
            };
            if !att.is_null() {
                let mut val: i64 = 0;
                if unsafe {
                    CFNumberGetValue(
                        att,
                        4, /* kCFNumberSInt64Type */
                        (&mut val as *mut i64).cast(),
                    )
                } {
                    self.last_ltr_token = Some(val);
                }
                // att is owned by the sample buffer; do not release.
            }
        }
        let result = self.build_encoded_frame(sample, frame.pts_us, codec);
        unsafe { CFRelease(sample as CFTypeRef) };
        let encoded = result?;
        if let Some(e) = &encoded {
            if e.keyframe {
                self.last_keyframe_pts_us = Some(frame.pts_us);
            }
        }
        Ok(encoded)
    }

    fn build_encoded_frame(
        &mut self,
        sample: CMSampleBufferRef,
        pts_us: u64,
        codec: Codec,
    ) -> Result<Option<EncodedFrame>> {
        let data_buffer = unsafe { CMSampleBufferGetDataBuffer(sample) };
        if data_buffer.is_null() {
            return Ok(None);
        }
        let mut length_at_offset: usize = 0;
        let mut total_length: usize = 0;
        let mut data_ptr: *mut u8 = ptr::null_mut();
        let status = unsafe {
            CMBlockBufferGetDataPointer(
                data_buffer,
                0,
                &mut length_at_offset,
                &mut total_length,
                &mut data_ptr,
            )
        };
        if status != 0 || data_ptr.is_null() || total_length == 0 {
            return Err(status_err("CMBlockBufferGetDataPointer", status));
        }
        let avcc = unsafe { std::slice::from_raw_parts(data_ptr, total_length) };
        let fmt = unsafe { CMSampleBufferGetFormatDescription(sample) };
        // Only keyframes carry (and need) parameter sets in the Annex-B output;
        // skip the per-frame FFI extraction on P-frames.
        let keyframe = annexb::avcc_contains_keyframe(codec, avcc, annexb::AVCC_NALU_LEN_SIZE)?;
        let (param_sets, nal_len) = if keyframe {
            Self::extract_param_sets(codec, fmt)
        } else {
            (annexb::ParamSets::default(), annexb::AVCC_NALU_LEN_SIZE)
        };

        let mut out = self.acquire_pool_buffer();
        out.clear();
        annexb::avcc_to_annexb(
            codec,
            if keyframe { Some(&param_sets) } else { None },
            avcc,
            nal_len,
            &mut out,
        )?;
        let frame_id = self.frame_id;
        self.frame_id = self.frame_id.wrapping_add(1);
        let owner = PoolBuf {
            vec: out,
            pool: self.pool.clone(),
        };
        let data = Bytes::from_owner(owner);
        Ok(Some(EncodedFrame::new(
            frame_id, pts_us, codec, keyframe, data,
        )))
    }
}

impl VtEncoder {
    /// Whether Long-Term Reference frames are enabled for this encoder.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_codec_apple::VtEncoder;
    /// let enc = VtEncoder::new();
    /// assert!(!enc.ltr_enabled());
    /// ```
    pub fn ltr_enabled(&self) -> bool {
        self.ltr_enabled
    }

    /// Enable or disable LTR (effective on next `configure`).
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_codec_apple::VtEncoder;
    /// let mut enc = VtEncoder::new();
    /// enc.set_ltr_enabled(true);
    /// // effective after configure; the flag is stored now
    /// ```
    pub fn set_ltr_enabled(&mut self, enabled: bool) {
        self.ltr_enabled = enabled;
    }

    /// Token reported by the most recent encoded LTR frame, if any.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_codec_apple::VtEncoder;
    /// let enc = VtEncoder::new();
    /// assert!(enc.last_ltr_token().is_none());
    /// ```
    pub fn last_ltr_token(&self) -> Option<i64> {
        self.last_ltr_token
    }

    /// Tell the encoder that the remote has received these LTR tokens, so they
    /// may be used as references on subsequent frames.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_codec_apple::VtEncoder;
    /// let mut enc = VtEncoder::new();
    /// enc.acknowledge_ltr(&[1, 2, 3]);
    /// ```
    pub fn acknowledge_ltr(&mut self, tokens: &[i64]) {
        self.pending_ack_ltr.extend_from_slice(tokens);
    }

    /// Request a refresh frame on the next encode (reference-frame invalidation).
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_codec_apple::VtEncoder;
    /// let mut enc = VtEncoder::new();
    /// enc.request_ltr_refresh();
    /// ```
    pub fn request_ltr_refresh(&mut self) {
        self.force_ltr_refresh = true;
    }
}

// SAFETY: VtEncoder is moved between threads but all of its raw pointer fields
// (LTR acknowledgement scratch buffer, slots) are only dereferenced on the
// thread that owns the encoder; the trait requires Send.
unsafe impl Send for VtEncoder {}

impl Default for VtEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoEncoder for VtEncoder {
    fn caps(&self) -> EncoderCaps {
        encoder_caps()
    }

    fn configure(&mut self, config: &EncoderConfig) -> Result<()> {
        config.validate()?;
        if config.width > 8192 || config.height > 8192 {
            return Err(Error::invalid_argument("encoder dimensions exceed maximum"));
        }
        let codec_type = match config.codec {
            Codec::H264 => CODEC_TYPE_H264,
            Codec::Hevc => CODEC_TYPE_HEVC,
            Codec::Av1 => {
                return Err(Error::unsupported(
                    "VideoToolbox AV1 encoding is not enabled",
                ))
            }
        };

        // Tear down any running session first.
        self.session = None;
        self.frame_id = 0;
        self.first_frame = true;
        self.last_keyframe_pts_us = None;
        self.last_ltr_token = None;
        self.pending_ack_ltr.clear();
        self.force_ltr_refresh = false;
        self.ltr_enabled = config.low_latency;
        self.pending.clear();
        self.encode_props_used = false;

        let source_attrs = Self::build_source_attrs(config.pixel_format);
        // Reuse the same attribute set for the zero-copy IOSurface path.
        let iosurface_attrs = Self::build_source_attrs(config.pixel_format);
        let session = Self::create_session(config, codec_type, &source_attrs)?;

        unsafe {
            // Low-latency live properties.
            Self::set_prop(
                session,
                kVTCompressionPropertyKey_RealTime,
                kCFBooleanTrue as CFTypeRef,
            );
            Self::set_prop(
                session,
                kVTCompressionPropertyKey_AllowFrameReordering,
                kCFBooleanFalse as CFTypeRef,
            );
            Self::set_prop(
                session,
                kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality,
                kCFBooleanTrue as CFTypeRef,
            );
            // At a high bitrate the low-latency H.264 encoder otherwise
            // spends bits on nearly invisible changes to flat desktop areas.
            // A minimum QP leaves it free to coarsen frames as the link slows.
            if config.low_latency && config.codec == Codec::H264 {
                let qp = CFNumberCreate(ptr::null(), 3, (&19i32 as *const i32).cast());
                if !qp.is_null() {
                    Self::set_prop(session, kVTCompressionPropertyKey_MinAllowedFrameQP, qp);
                    CFRelease(qp);
                }
            }
            // Larger captures are scaled to the stream size without distortion.
            let mut transfer = Dict::new();
            transfer.set_raw(
                kVTPixelTransferPropertyKey_ScalingMode,
                kVTScalingMode_Letterbox as CFTypeRef,
            );
            Self::set_prop(
                session,
                kVTCompressionPropertyKey_PixelTransferProperties,
                transfer.as_ref() as CFTypeRef,
            );
            // Keep at most one frame in flight inside the encoder; avoids
            // queueing and keeps latency low under load.
            let n = CFNumberCreate(ptr::null(), 3, (&1i32 as *const i32).cast());
            if !n.is_null() {
                VTSessionSetProperty(session, kVTCompressionPropertyKey_MaxFrameDelayCount, n);
                CFRelease(n);
            }
            // Enable Long-Term Reference frames when requested (interactive,
            // low-latency streaming). LTR lets the encoder recover from packet
            // loss with a refresh frame instead of a full IDR.
            if self.ltr_enabled {
                Self::set_prop(
                    session,
                    kVTCompressionPropertyKey_EnableLTR,
                    kCFBooleanTrue as CFTypeRef,
                );
            }
            // Very long GOP: keyframes come from ForceKeyFrame (and the
            // software safety net in `encode_inner`).
            let n = CFNumberCreate(ptr::null(), 3, (&(i32::MAX / 2) as *const i32).cast());
            if !n.is_null() {
                VTSessionSetProperty(session, kVTCompressionPropertyKey_MaxKeyFrameInterval, n);
                CFRelease(n);
            }
            let n = CFNumberCreate(ptr::null(), 3, (&(i32::MAX / 2) as *const i32).cast());
            if !n.is_null() {
                VTSessionSetProperty(
                    session,
                    kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration,
                    n,
                );
                CFRelease(n);
            }
            let profile = match config.codec {
                Codec::H264 => kVTProfileLevel_H264_High_AutoLevel,
                Codec::Hevc => {
                    if config.pixel_format == PixelFormat::P010 {
                        kVTProfileLevel_HEVC_Main10_AutoLevel
                    } else {
                        kVTProfileLevel_HEVC_Main_AutoLevel
                    }
                }
                Codec::Av1 => kVTProfileLevel_H264_High_AutoLevel,
            };
            Self::set_prop(
                session,
                kVTCompressionPropertyKey_ProfileLevel,
                profile as CFTypeRef,
            );
        }
        self.session = Some(EncoderSession {
            session,
            width: config.width,
            height: config.height,
            codec: config.codec,
            cpu_pixel_buffer: None,
            iosurface_attrs,
        });
        // Apply fps and bitrate through the live setters (same properties).
        self.apply_fps(config.fps)?;
        self.apply_bitrate(config.bitrate_kbps)?;
        self.config = Some(config.clone());

        // Apply color metadata (SDR by default; HDR via set_color).
        let _ = self.apply_color(self.color);
        let _ = unsafe { VTCompressionSessionPrepareToEncodeFrames(session) };
        Ok(())
    }

    fn encode(
        &mut self,
        frame: &CapturedFrame,
        force_keyframe: bool,
    ) -> Result<Option<EncodedFrame>> {
        self.encode_inner(frame, force_keyframe)
    }

    fn set_bitrate(&mut self, kbps: u32) -> Result<()> {
        if kbps == 0 {
            return Err(Error::invalid_argument("bitrate must be non-zero"));
        }
        self.apply_bitrate(kbps)?;
        if let Some(c) = &mut self.config {
            c.bitrate_kbps = kbps;
        }
        Ok(())
    }

    fn set_fps(&mut self, fps: u32) -> Result<()> {
        if fps == 0 {
            return Err(Error::invalid_argument("fps must be non-zero"));
        }
        self.apply_fps(fps)?;
        if let Some(c) = &mut self.config {
            c.fps = fps;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        if let Some(s) = &self.session {
            let status =
                unsafe { VTCompressionSessionCompleteFrames(s.session, CMTime::invalid()) };
            if status != 0 {
                return Err(status_err("VTCompressionSessionCompleteFrames", status));
            }
        }
        Ok(())
    }
}

impl VtEncoder {
    fn apply_bitrate(&self, kbps: u32) -> Result<()> {
        let s = self
            .session
            .as_ref()
            .ok_or_else(|| Error::invalid_state("encoder not configured"))?;
        Self::set_bitrate_prop(s.session, s.codec, kbps);
        Ok(())
    }

    fn apply_fps(&self, fps: u32) -> Result<()> {
        let s = self
            .session
            .as_ref()
            .ok_or_else(|| Error::invalid_state("encoder not configured"))?;
        unsafe {
            let n = CFNumberCreate(ptr::null(), 3, (&(fps as i32) as *const i32).cast());
            if !n.is_null() {
                VTSessionSetProperty(s.session, kVTCompressionPropertyKey_ExpectedFrameRate, n);
                CFRelease(n);
            }
        }
        Ok(())
    }

    fn apply_color(&self, color: sr_core::ColorInfo) -> Result<()> {
        let s = self
            .session
            .as_ref()
            .ok_or_else(|| Error::invalid_state("encoder not configured"))?;
        unsafe {
            let prim = match color.primaries {
                sr_core::ColorPrimaries::Bt709 => kCVImageBufferColorPrimaries_ITU_R_709_2,
                sr_core::ColorPrimaries::Bt2020 => kCVImageBufferColorPrimaries_ITU_R_2020,
                sr_core::ColorPrimaries::DciP3 => kCVImageBufferColorPrimaries_DCI_P3,
                sr_core::ColorPrimaries::DisplayP3 => kCVImageBufferColorPrimaries_P3_D65,
            };
            let tf = match color.transfer {
                sr_core::TransferFunction::Sdr => kCVImageBufferTransferFunction_ITU_R_709_2,
                sr_core::TransferFunction::Pq => kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ,
                sr_core::TransferFunction::Hlg => kCVImageBufferTransferFunction_ITU_R_2100_HLG,
                sr_core::TransferFunction::Linear => kCVImageBufferTransferFunction_Linear,
            };
            let mx = match color.matrix {
                sr_core::MatrixCoefficients::Bt709 => kCVImageBufferYCbCrMatrix_ITU_R_709_2,
                sr_core::MatrixCoefficients::Bt2020Ncl | sr_core::MatrixCoefficients::Bt2020Cl => {
                    kCVImageBufferYCbCrMatrix_ITU_R_2020
                }
                sr_core::MatrixCoefficients::Identity => kCVImageBufferYCbCrMatrix_ITU_R_709_2,
            };
            VTSessionSetProperty(
                s.session,
                kVTCompressionPropertyKey_ColorPrimaries,
                prim as CFTypeRef,
            );
            VTSessionSetProperty(
                s.session,
                kVTCompressionPropertyKey_TransferFunction,
                tf as CFTypeRef,
            );
            VTSessionSetProperty(
                s.session,
                kVTCompressionPropertyKey_YCbCrMatrix,
                mx as CFTypeRef,
            );
        }
        Ok(())
    }

    /// Current color information of the encoded stream.
    pub fn color(&self) -> sr_core::ColorInfo {
        self.color
    }

    /// Set the color information (primaries / transfer / matrix) of the
    /// encoded stream. Use [`sr_core::ColorInfo::HDR10`] or
    /// [`sr_core::ColorInfo::HLG`] for HDR streams. Applies live when a
    /// session is configured.
    pub fn set_color(&mut self, color: sr_core::ColorInfo) -> Result<()> {
        self.color = color;
        if self.session.is_some() {
            self.apply_color(color)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cv_pixel_format_roundtrip() {
        for pf in [PixelFormat::Bgra8, PixelFormat::Nv12, PixelFormat::P010] {
            let cv = cv_pixel_format(pf);
            assert_eq!(pixel_format_from_cv(cv), Some(pf));
        }
    }

    #[test]
    fn pixel_format_from_cv_unknown_is_none() {
        assert!(pixel_format_from_cv(0).is_none());
        assert!(pixel_format_from_cv(0xDEAD_BEEF).is_none());
    }

    #[test]
    fn cv_pixel_format_values() {
        assert_eq!(cv_pixel_format(PixelFormat::Bgra8), PIXEL_FORMAT_BGRA);
        assert_eq!(cv_pixel_format(PixelFormat::Nv12), PIXEL_FORMAT_420V);
        assert_eq!(cv_pixel_format(PixelFormat::P010), PIXEL_FORMAT_X420);
    }

    #[test]
    fn encoder_caps_sane() {
        let c = encoder_caps();
        assert!(c.supports_codec(sr_core::Codec::H264));
        assert!(c.supports_codec(sr_core::Codec::Hevc));
        assert!(!c.supports_codec(sr_core::Codec::Av1));
        assert!(c.hardware);
        assert!(c.dynamic_bitrate);
        assert!(c.dynamic_fps);
    }

    #[test]
    fn encode_before_configure_returns_error() {
        let mut e = VtEncoder::new();
        let surface = sr_core::NativeSurface::Cpu(sr_core::CpuFrame {
            planes: vec![].into(),
            width: 64,
            height: 64,
            format: sr_core::PixelFormat::Nv12,
        });
        let frame = sr_core::CapturedFrame::new(
            0,
            sr_core::Resolution::new(64, 64),
            sr_core::PixelFormat::Nv12,
            surface,
        );
        assert!(e.encode(&frame, false).is_err());
    }

    #[test]
    fn configure_av1_is_unsupported() {
        let mut e = VtEncoder::new();
        let cfg = EncoderConfig {
            codec: sr_core::Codec::Av1,
            width: 64,
            height: 64,
            fps: 30,
            bitrate_kbps: 1000,
            pixel_format: sr_core::PixelFormat::Nv12,
            low_latency: true,
            intra_refresh: false,
            keyframe_interval_ms: 0,
        };
        assert!(e.configure(&cfg).is_err());
    }

    #[test]
    fn configure_zero_dimensions_is_invalid() {
        let mut e = VtEncoder::new();
        let cfg = EncoderConfig {
            codec: sr_core::Codec::H264,
            width: 0,
            height: 64,
            fps: 30,
            bitrate_kbps: 1000,
            pixel_format: sr_core::PixelFormat::Nv12,
            low_latency: true,
            intra_refresh: false,
            keyframe_interval_ms: 0,
        };
        assert!(e.configure(&cfg).is_err());
    }

    #[test]
    fn configure_oversized_dimensions_is_invalid() {
        let mut e = VtEncoder::new();
        let cfg = EncoderConfig {
            codec: sr_core::Codec::H264,
            width: 10000,
            height: 64,
            fps: 30,
            bitrate_kbps: 1000,
            pixel_format: sr_core::PixelFormat::Nv12,
            low_latency: true,
            intra_refresh: false,
            keyframe_interval_ms: 0,
        };
        assert!(e.configure(&cfg).is_err());
    }

    #[test]
    fn encode_without_configure_is_invalid_state() {
        let mut e = VtEncoder::new();
        let frame = sr_core::CapturedFrame::new(
            0,
            sr_core::Resolution::new(64, 64),
            sr_core::PixelFormat::Nv12,
            sr_core::NativeSurface::Cpu(sr_core::CpuFrame::zeroed(
                sr_core::PixelFormat::Nv12,
                64,
                64,
            )),
        );
        assert!(e.encode(&frame, false).is_err());
    }

    #[test]
    fn ltr_helpers_accumulate_state() {
        let mut e = VtEncoder::new();
        assert!(!e.ltr_enabled());
        assert!(e.last_ltr_token().is_none());
        e.set_ltr_enabled(true);
        assert!(e.ltr_enabled());
        e.acknowledge_ltr(&[1, 2]);
        e.acknowledge_ltr(&[3]);
        e.request_ltr_refresh();
        // State is private; exercise through public surface only: no panic and
        // flag round-trips.
        assert!(e.ltr_enabled());
    }

    #[test]
    fn encode_rejects_undersized_bgra_plane() {
        let mut e = VtEncoder::new();
        let cfg = EncoderConfig {
            codec: sr_core::Codec::H264,
            width: 64,
            height: 64,
            fps: 30,
            bitrate_kbps: 1000,
            pixel_format: sr_core::PixelFormat::Bgra8,
            low_latency: true,
            intra_refresh: false,
            keyframe_interval_ms: 0,
        };
        // configure may fail on this machine's VT caps for BGRA; skip if so.
        if e.configure(&cfg).is_err() {
            return;
        }
        let mut frame = sr_core::CpuFrame::zeroed(sr_core::PixelFormat::Bgra8, 64, 64);
        // Shrink the plane so it is too small.
        frame.planes[0] = sr_core::Plane::new(bytes::Bytes::from(vec![0u8; 4]), 64 * 4);
        let surface = sr_core::NativeSurface::Cpu(frame);
        let cf = sr_core::CapturedFrame::new(
            0,
            sr_core::Resolution::new(64, 64),
            sr_core::PixelFormat::Bgra8,
            surface,
        );
        assert!(e.encode(&cf, false).is_err());
    }

    #[test]
    fn encode_rejects_oversized_stride_overflow() {
        let mut e = VtEncoder::new();
        let cfg = EncoderConfig {
            codec: sr_core::Codec::H264,
            width: 64,
            height: 64,
            fps: 30,
            bitrate_kbps: 1000,
            pixel_format: sr_core::PixelFormat::Nv12,
            low_latency: true,
            intra_refresh: false,
            keyframe_interval_ms: 0,
        };
        if e.configure(&cfg).is_err() {
            return;
        }
        let mut frame = sr_core::CpuFrame::zeroed(sr_core::PixelFormat::Nv12, 64, 64);
        // stride claims an enormous value; data is small.
        frame.planes[0] =
            sr_core::Plane::new(bytes::Bytes::from(vec![0u8; 64 * 64]), usize::MAX / 4);
        let surface = sr_core::NativeSurface::Cpu(frame);
        let cf = sr_core::CapturedFrame::new(
            0,
            sr_core::Resolution::new(64, 64),
            sr_core::PixelFormat::Nv12,
            surface,
        );
        assert!(e.encode(&cf, false).is_err());
    }

    #[test]
    fn color_defaults_to_sdr_and_round_trips() {
        let mut e = VtEncoder::new();
        assert_eq!(e.color(), sr_core::ColorInfo::SDR);
        let _ = e.set_color(sr_core::ColorInfo::HDR10);
        assert_eq!(e.color(), sr_core::ColorInfo::HDR10);
        let _ = e.set_color(sr_core::ColorInfo::HLG);
        assert_eq!(e.color(), sr_core::ColorInfo::HLG);
    }

    #[test]
    fn flush_before_configure_is_ok() {
        let mut e = VtEncoder::new();
        assert!(e.flush().is_ok());
    }

    #[test]
    fn set_bitrate_and_fps_unconfigured_error() {
        let mut e = VtEncoder::new();
        assert!(e.set_bitrate(1000).is_err());
        assert!(e.set_fps(30).is_err());
    }

    #[test]
    fn set_bitrate_and_fps_reject_zero() {
        let mut e = VtEncoder::new();
        assert!(e.set_bitrate(0).is_err());
        assert!(e.set_fps(0).is_err());
    }
}
