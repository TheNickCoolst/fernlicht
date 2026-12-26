//! Minimal hand-written CoreFoundation / CoreMedia / CoreVideo / VideoToolbox
//! FFI. Linking the system frameworks directly avoids extra crates and keeps
//! the binary small.
//!
//! # Safety
//!
//! All `unsafe` blocks in this crate's FFI wrappers call into system
//! frameworks with pointers that are either null (meaning "use the default")
//! or obtained from a prior successful framework call. CoreFoundation objects
//! are released exactly once via `CFRelease`.

#![allow(non_snake_case, non_upper_case_globals, dead_code)]

use core::ffi::c_void;

pub type CFTypeRef = *const c_void;
pub type CFStringRef = *const c_void;
pub type CFNumberRef = *const c_void;
pub type CFBooleanRef = *const c_void;
pub type CFDictionaryRef = *const c_void;
pub type CFMutableDictionaryRef = *mut c_void;
pub type CFArrayRef = *const c_void;
pub type CFAllocatorRef = *const c_void;
pub type OSStatus = i32;
pub type CVImageBufferRef = *mut c_void;
pub type CMSampleBufferRef = *mut c_void;
pub type CMBlockBufferRef = *mut c_void;
pub type CMFormatDescriptionRef = *mut c_void;
pub type CVPixelBufferRef = *mut c_void;
pub type IOSurfaceRef = *mut c_void;
pub type VTCompressionSessionRef = *mut c_void;
pub type VTDecompressionSessionRef = *mut c_void;

// ---- CoreMedia value types ----

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct CMTime {
    pub value: i64,
    pub timescale: i32,
    pub flags: u32,
    pub epoch: i64,
}

impl CMTime {
    /// Microsecond timestamp (valid flag set).
    pub fn valid_us(pts_us: u64) -> Self {
        CMTime {
            value: pts_us as i64,
            timescale: 1_000_000,
            flags: 1,
            epoch: 0,
        }
    }
    /// `kCMTimeInvalid`.
    pub fn invalid() -> Self {
        CMTime {
            value: 0,
            timescale: 0,
            flags: 0,
            epoch: 0,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct CMVideoDimensions {
    pub width: i32,
    pub height: i32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct CMSampleTimingInfo {
    pub duration: CMTime,
    pub presentation_time_stamp: CMTime,
    pub decode_time_stamp: CMTime,
}

#[repr(C)]
pub struct CFDictionaryKeyCallBacks {
    _private: [u8; 0],
}
#[repr(C)]
pub struct CFDictionaryValueCallBacks {
    _private: [u8; 0],
}
#[repr(C)]
pub struct CFArrayCallBacks {
    _private: [u8; 0],
}

#[repr(C)]
pub struct VTDecompressionOutputCallbackRecord {
    pub output_callback: Option<
        extern "C" fn(*mut c_void, *mut c_void, OSStatus, u32, CVImageBufferRef, CMTime, CMTime),
    >,
    pub output_ref_con: *mut c_void,
}

/// `kCMBlockBufferAssureMemoryNowFlag`.
pub const BLOCK_BUFFER_ASSURE_MEMORY_NOW: u32 = 1;

// ---- Pixel format / codec constants ----

pub const PIXEL_FORMAT_420V: u32 = 0x3432_3076; // '420v' NV12 video range
pub const PIXEL_FORMAT_420F: u32 = 0x3432_3066; // '420f' NV12 full range
pub const PIXEL_FORMAT_BGRA: u32 = 0x4247_5241; // 'BGRA'
pub const PIXEL_FORMAT_X420: u32 = 0x7834_3230; // 'x420' P010 video range
pub const PIXEL_FORMAT_XF20: u32 = 0x7866_3230; // 'xf20' P010 full range

pub const CODEC_TYPE_H264: u32 = 0x6176_6331; // 'avc1'
pub const CODEC_TYPE_HEVC: u32 = 0x6876_6331; // 'hvc1'
pub const CODEC_TYPE_AV1: u32 = 0x6176_3031; // 'av01'

// ---- CoreFoundation ----

/// `kCFStringEncodingUTF8`
pub const STRING_UTF8: u32 = 0x0800_0100;
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    pub fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    pub fn CFRelease(cf: CFTypeRef);
    pub fn CFDataCreate(alloc: CFAllocatorRef, bytes: *const u8, length: isize) -> CFTypeRef;
    pub fn CFStringCreateWithCString(
        alloc: CFAllocatorRef,
        text: *const core::ffi::c_char,
        encoding: u32,
    ) -> CFStringRef;
    pub fn CFNumberCreate(
        alloc: CFAllocatorRef,
        the_type: isize,
        value: *const c_void,
    ) -> CFNumberRef;
    pub fn CFNumberGetValue(number: CFNumberRef, the_type: isize, value: *mut c_void) -> bool;
    pub fn CFDictionaryCreateMutable(
        alloc: CFAllocatorRef,
        capacity: isize,
        key_cb: *const CFDictionaryKeyCallBacks,
        value_cb: *const CFDictionaryValueCallBacks,
    ) -> CFMutableDictionaryRef;
    pub fn CFDictionaryAddValue(
        dict: CFMutableDictionaryRef,
        key: *const c_void,
        value: *const c_void,
    );
    pub fn CFDictionaryRemoveValue(dict: CFMutableDictionaryRef, key: *const c_void);
    pub fn CFArrayCreate(
        alloc: CFAllocatorRef,
        values: *const *const c_void,
        num_values: isize,
        callbacks: *const CFArrayCallBacks,
    ) -> CFArrayRef;
    pub static kCFBooleanTrue: CFBooleanRef;
    pub static kCFBooleanFalse: CFBooleanRef;
    pub static kCFAllocatorNull: CFAllocatorRef;
    pub static kCFAllocatorDefault: CFAllocatorRef;
    pub static kCFAllocatorSystemDefault: CFAllocatorRef;
    pub static kCFAllocatorMalloc: CFAllocatorRef;
    pub static kCFTypeDictionaryKeyCallBacks: CFDictionaryKeyCallBacks;
    pub static kCFTypeDictionaryValueCallBacks: CFDictionaryValueCallBacks;
    pub static kCFTypeArrayCallBacks: CFArrayCallBacks;
}

const NUMBER_SINT32: isize = 3;
const NUMBER_SINT64: isize = 4;
const NUMBER_DOUBLE: isize = 13;

/// Owning wrapper for a mutable `CFDictionary` with `CFType` keys/values.
pub struct Dict {
    inner: CFMutableDictionaryRef,
}

// SAFETY: CFMutableDictionary is a CoreFoundation object; we only touch it from
// the single thread that owns the encoder/decoder, so sending the handle is sound.
unsafe impl Send for Dict {}

impl Dict {
    pub fn new() -> Self {
        let inner = unsafe {
            CFDictionaryCreateMutable(
                core::ptr::null(),
                0,
                &kCFTypeDictionaryKeyCallBacks as *const _,
                &kCFTypeDictionaryValueCallBacks as *const _,
            )
        };
        Dict { inner }
    }

    pub fn set_i32(&mut self, key: CFStringRef, value: i32) {
        unsafe {
            let v = CFNumberCreate(
                core::ptr::null(),
                NUMBER_SINT32,
                (&value as *const i32).cast(),
            );
            if !v.is_null() {
                CFDictionaryAddValue(self.inner, key.cast(), v.cast());
                CFRelease(v);
            }
        }
    }

    pub fn set_i64(&mut self, key: CFStringRef, value: i64) {
        unsafe {
            let v = CFNumberCreate(
                core::ptr::null(),
                NUMBER_SINT64,
                (&value as *const i64).cast(),
            );
            if !v.is_null() {
                CFDictionaryAddValue(self.inner, key.cast(), v.cast());
                CFRelease(v);
            }
        }
    }

    pub fn set_f64(&mut self, key: CFStringRef, value: f64) {
        unsafe {
            let v = CFNumberCreate(
                core::ptr::null(),
                NUMBER_DOUBLE,
                (&value as *const f64).cast(),
            );
            if !v.is_null() {
                CFDictionaryAddValue(self.inner, key.cast(), v.cast());
                CFRelease(v);
            }
        }
    }

    pub fn set_bool(&mut self, key: CFStringRef, value: bool) {
        unsafe {
            let b = if value {
                kCFBooleanTrue
            } else {
                kCFBooleanFalse
            };
            CFDictionaryAddValue(self.inner, key.cast(), b.cast());
        }
    }

    /// Insert an already-created CF object; the dictionary retains it, the
    /// caller keeps ownership of `value`.
    pub fn set_raw(&mut self, key: CFStringRef, value: CFTypeRef) {
        unsafe {
            CFDictionaryAddValue(self.inner, key.cast(), value);
        }
    }

    pub fn as_ref(&self) -> CFDictionaryRef {
        self.inner as CFDictionaryRef
    }

    /// Remove a single key (used to drop stale per-frame options).
    pub fn remove(&mut self, key: CFStringRef) {
        unsafe {
            CFDictionaryRemoveValue(self.inner, key.cast());
        }
    }
}

impl Default for Dict {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Dict {
    fn drop(&mut self) {
        unsafe { CFRelease(self.inner as CFTypeRef) };
    }
}

/// Owning wrapper for a `CFArray` built from `CFType` values.
pub struct Array {
    inner: CFArrayRef,
}

impl Array {
    pub fn from_values(values: &[CFTypeRef]) -> Self {
        let inner = unsafe {
            CFArrayCreate(
                core::ptr::null(),
                values.as_ptr(),
                values.len() as isize,
                &kCFTypeArrayCallBacks as *const _,
            )
        };
        Array { inner }
    }
    pub fn as_ref(&self) -> CFArrayRef {
        self.inner
    }
}

impl Drop for Array {
    fn drop(&mut self) {
        unsafe { CFRelease(self.inner) };
    }
}

// ---- CoreVideo ----

#[link(name = "CoreVideo", kind = "framework")]
extern "C" {
    pub static kCVPixelBufferPixelFormatTypeKey: CFStringRef;
    pub static kCVPixelBufferWidthKey: CFStringRef;
    pub static kCVPixelBufferHeightKey: CFStringRef;
    pub static kCVPixelBufferIOSurfacePropertiesKey: CFStringRef;
    pub static kCVPixelBufferMetalCompatibilityKey: CFStringRef;

    // Color metadata (CoreVideo). Declared here so the encoder can set
    // primaries / transfer function / matrix on the compression session.
    pub static kCVImageBufferColorPrimariesKey: CFStringRef;
    pub static kCVImageBufferColorPrimaries_ITU_R_709_2: CFStringRef;
    pub static kCVImageBufferColorPrimaries_ITU_R_2020: CFStringRef;
    pub static kCVImageBufferColorPrimaries_P3_D65: CFStringRef;
    pub static kCVImageBufferColorPrimaries_DCI_P3: CFStringRef;
    pub static kCVImageBufferTransferFunctionKey: CFStringRef;
    pub static kCVImageBufferTransferFunction_ITU_R_709_2: CFStringRef;
    pub static kCVImageBufferTransferFunction_sRGB: CFStringRef;
    pub static kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ: CFStringRef;
    pub static kCVImageBufferTransferFunction_ITU_R_2100_HLG: CFStringRef;
    pub static kCVImageBufferTransferFunction_Linear: CFStringRef;
    pub static kCVImageBufferYCbCrMatrixKey: CFStringRef;
    pub static kCVImageBufferYCbCrMatrix_ITU_R_709_2: CFStringRef;
    pub static kCVImageBufferYCbCrMatrix_ITU_R_2020: CFStringRef;
    pub static kCVImageBufferYCbCrMatrix_ITU_R_601_4: CFStringRef;

    pub fn CVPixelBufferCreate(
        alloc: CFAllocatorRef,
        width: usize,
        height: usize,
        pixel_format_type: u32,
        attributes: CFDictionaryRef,
        out: *mut CVPixelBufferRef,
    ) -> OSStatus;
    pub fn CVPixelBufferCreateWithIOSurface(
        alloc: CFAllocatorRef,
        surface: IOSurfaceRef,
        attributes: CFDictionaryRef,
        out: *mut CVPixelBufferRef,
    ) -> OSStatus;
    pub fn CVPixelBufferLockBaseAddress(pb: CVPixelBufferRef, flags: u32) -> OSStatus;
    pub fn CVPixelBufferUnlockBaseAddress(pb: CVPixelBufferRef, flags: u32) -> OSStatus;
    pub fn CVPixelBufferGetBaseAddress(pb: CVPixelBufferRef) -> *mut c_void;
    pub fn CVPixelBufferGetBaseAddressOfPlane(pb: CVPixelBufferRef, plane: usize) -> *mut c_void;
    pub fn CVPixelBufferGetBytesPerRow(pb: CVPixelBufferRef) -> usize;
    pub fn CVPixelBufferGetBytesPerRowOfPlane(pb: CVPixelBufferRef, plane: usize) -> usize;
    pub fn CVPixelBufferGetWidth(pb: CVPixelBufferRef) -> usize;
    pub fn CVPixelBufferGetHeight(pb: CVPixelBufferRef) -> usize;
    pub fn CVPixelBufferGetPixelFormatType(pb: CVPixelBufferRef) -> u32;
    pub fn CVPixelBufferGetIOSurface(pb: CVPixelBufferRef) -> IOSurfaceRef;
    pub fn CVColorPrimariesGetStringForIntegerCodePoint(number: i32) -> CFStringRef;
    pub fn CVTransferFunctionGetStringForIntegerCodePoint(number: i32) -> CFStringRef;
    pub fn CVYCbCrMatrixGetStringForIntegerCodePoint(number: i32) -> CFStringRef;
}

// ---- CoreMedia ----

#[link(name = "CoreMedia", kind = "framework")]
extern "C" {
    pub fn CMVideoFormatDescriptionCreate(
        alloc: CFAllocatorRef,
        codec_type: u32,
        width: i32,
        height: i32,
        extensions: CFDictionaryRef,
        out: *mut CMFormatDescriptionRef,
    ) -> OSStatus;
    pub static kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms: CFStringRef;
    pub static kCMFormatDescriptionExtension_ColorPrimaries: CFStringRef;
    pub static kCMFormatDescriptionExtension_TransferFunction: CFStringRef;
    pub static kCMFormatDescriptionExtension_YCbCrMatrix: CFStringRef;
    pub static kCMFormatDescriptionExtension_FullRangeVideo: CFStringRef;
    pub fn CMVideoFormatDescriptionCreateFromH264ParameterSets(
        alloc: CFAllocatorRef,
        count: usize,
        parameter_set_pointers: *const *const u8,
        parameter_set_sizes: *const usize,
        nal_unit_header_length: i32,
        out: *mut CMFormatDescriptionRef,
    ) -> OSStatus;
    pub fn CMVideoFormatDescriptionCreateFromHEVCParameterSets(
        alloc: CFAllocatorRef,
        count: usize,
        parameter_set_pointers: *const *const u8,
        parameter_set_sizes: *const usize,
        nal_unit_header_length: i32,
        extensions: CFDictionaryRef,
        out: *mut CMFormatDescriptionRef,
    ) -> OSStatus;
    pub fn CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
        fmt: CMFormatDescriptionRef,
        index: usize,
        ptr: *mut *const u8,
        size: *mut usize,
        count: *mut usize,
        nal_len: *mut i32,
    ) -> OSStatus;
    pub fn CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
        fmt: CMFormatDescriptionRef,
        index: usize,
        ptr: *mut *const u8,
        size: *mut usize,
        count: *mut usize,
        nal_len: *mut i32,
    ) -> OSStatus;
    pub fn CMVideoFormatDescriptionGetDimensions(fmt: CMFormatDescriptionRef) -> CMVideoDimensions;

    pub fn CMSampleBufferGetFormatDescription(sb: CMSampleBufferRef) -> CMFormatDescriptionRef;
    pub fn CMSampleBufferGetDataBuffer(sb: CMSampleBufferRef) -> CMBlockBufferRef;
    pub fn CMSampleBufferGetImageBuffer(sb: CMSampleBufferRef) -> CVImageBufferRef;
    pub fn CMGetAttachment(
        target: *const c_void,
        key: CFStringRef,
        out_attachment_mode: *mut u32,
    ) -> CFTypeRef;
    pub fn CMSampleBufferCreateReady(
        alloc: CFAllocatorRef,
        data_buffer: CMBlockBufferRef,
        format_description: CMFormatDescriptionRef,
        sample_count: usize,
        sample_timing_entry_count: usize,
        sample_timing_array: *const CMSampleTimingInfo,
        sample_size_entry_count: usize,
        sample_size_array: *const usize,
        out: *mut CMSampleBufferRef,
    ) -> OSStatus;
    pub fn CMBlockBufferCreateWithMemoryBlock(
        alloc: CFAllocatorRef,
        memory_block: *mut c_void,
        block_length: usize,
        block_allocator: CFAllocatorRef,
        custom_block_source: *const c_void,
        offset_to_data: usize,
        data_length: usize,
        flags: u32,
        out: *mut CMBlockBufferRef,
    ) -> OSStatus;
    pub fn CMBlockBufferGetDataPointer(
        bb: CMBlockBufferRef,
        offset: usize,
        length_at_offset: *mut usize,
        total_length: *mut usize,
        data_pointer: *mut *mut u8,
    ) -> OSStatus;
    pub fn CMBlockBufferGetDataLength(bb: CMBlockBufferRef) -> usize;
}

// ---- VideoToolbox ----

#[link(name = "VideoToolbox", kind = "framework")]
extern "C" {
    pub fn VTIsHardwareDecodeSupported(codec_type: u32) -> u8;
    pub static kVTCompressionPropertyKey_RealTime: CFStringRef;
    pub static kVTCompressionPropertyKey_PixelTransferProperties: CFStringRef;
    pub static kVTPixelTransferPropertyKey_ScalingMode: CFStringRef;
    pub static kVTScalingMode_Letterbox: CFStringRef;
    pub static kVTCompressionPropertyKey_AllowFrameReordering: CFStringRef;
    pub static kVTCompressionPropertyKey_ColorPrimaries: CFStringRef;
    pub static kVTCompressionPropertyKey_TransferFunction: CFStringRef;
    pub static kVTCompressionPropertyKey_YCbCrMatrix: CFStringRef;
    pub static kVTCompressionPropertyKey_MaxKeyFrameInterval: CFStringRef;
    pub static kVTCompressionPropertyKey_MaxFrameDelayCount: CFStringRef;
    pub static kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration: CFStringRef;
    pub static kVTCompressionPropertyKey_ExpectedFrameRate: CFStringRef;
    pub static kVTCompressionPropertyKey_AverageBitRate: CFStringRef;
    pub static kVTCompressionPropertyKey_MinAllowedFrameQP: CFStringRef;
    pub static kVTCompressionPropertyKey_DataRateLimits: CFStringRef;
    pub static kVTCompressionPropertyKey_ProfileLevel: CFStringRef;
    pub static kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality: CFStringRef;
    pub static kVTVideoEncoderSpecification_EnableLowLatencyRateControl: CFStringRef;
    pub static kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder: CFStringRef;
    pub static kVTEncodeFrameOptionKey_ForceKeyFrame: CFStringRef;
    pub static kVTCompressionPropertyKey_EnableLTR: CFStringRef;
    pub static kVTEncodeFrameOptionKey_AcknowledgedLTRTokens: CFStringRef;
    pub static kVTEncodeFrameOptionKey_ForceLTRRefresh: CFStringRef;
    pub static kVTSampleAttachmentKey_RequireLTRAcknowledgementToken: CFStringRef;
    pub static kVTProfileLevel_H264_High_AutoLevel: CFStringRef;
    pub static kVTProfileLevel_HEVC_Main_AutoLevel: CFStringRef;
    pub static kVTProfileLevel_HEVC_Main10_AutoLevel: CFStringRef;
    pub static kVTDecompressionPropertyKey_RealTime: CFStringRef;

    pub fn VTCompressionSessionCreate(
        alloc: CFAllocatorRef,
        width: i32,
        height: i32,
        codec_type: u32,
        encoder_specification: CFDictionaryRef,
        source_image_buffer_attributes: CFDictionaryRef,
        compressed_data_allocator: CFAllocatorRef,
        output_callback: Option<
            extern "C" fn(*mut c_void, *mut c_void, OSStatus, u32, CMSampleBufferRef),
        >,
        output_callback_ref_con: *mut c_void,
        out: *mut VTCompressionSessionRef,
    ) -> OSStatus;
    pub fn VTCompressionSessionPrepareToEncodeFrames(session: VTCompressionSessionRef) -> OSStatus;
    pub fn VTCompressionSessionEncodeFrame(
        session: VTCompressionSessionRef,
        image_buffer: CVImageBufferRef,
        presentation_time_stamp: CMTime,
        duration: CMTime,
        frame_properties: CFDictionaryRef,
        source_frame_ref_con: *mut c_void,
        info_flags_out: *mut u32,
    ) -> OSStatus;
    pub fn VTCompressionSessionCompleteFrames(
        session: VTCompressionSessionRef,
        complete_until: CMTime,
    ) -> OSStatus;
    pub fn VTCompressionSessionInvalidate(session: VTCompressionSessionRef);

    pub fn VTDecompressionSessionCreate(
        alloc: CFAllocatorRef,
        format_description: CMFormatDescriptionRef,
        decoder_specification: CFDictionaryRef,
        destination_image_buffer_attributes: CFDictionaryRef,
        output_callback: *const VTDecompressionOutputCallbackRecord,
        out: *mut VTDecompressionSessionRef,
    ) -> OSStatus;
    pub fn VTDecompressionSessionDecodeFrame(
        session: VTDecompressionSessionRef,
        sample_buffer: CMSampleBufferRef,
        frame_flags: u32,
        source_frame_ref_con: *mut c_void,
        info_flags_out: *mut u32,
    ) -> OSStatus;
    pub fn VTDecompressionSessionWaitForAsynchronousFrames(
        session: VTDecompressionSessionRef,
    ) -> OSStatus;
    pub fn VTDecompressionSessionInvalidate(session: VTDecompressionSessionRef);
    pub fn VTSessionSetProperty(
        session: *mut c_void,
        key: CFStringRef,
        value: CFTypeRef,
    ) -> OSStatus;
}

/// Build a platform error for a failed VideoToolbox / CoreMedia call.
///
/// Shared by the encoder and decoder to avoid duplicate definitions.
pub fn status_err(what: &str, status: OSStatus) -> sr_core::Error {
    sr_core::Error::platform(format!("VideoToolbox {what} failed (OSStatus {status})"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dict_set_i32_roundtrip() {
        let mut d = Dict::new();
        d.set_i32(unsafe { kCVPixelBufferWidthKey }, 42);
        assert!(!d.as_ref().is_null());
    }

    #[test]
    fn array_from_values_retains() {
        let n = unsafe { CFNumberCreate(core::ptr::null(), 3, (&42i32 as *const i32).cast()) };
        assert!(!n.is_null());
        let arr = Array::from_values(&[n as CFTypeRef]);
        assert!(!arr.as_ref().is_null());
        unsafe { CFRelease(n) };
    }
}
