//! Hand-written minimal FFI subset of libva (no bindgen, no build-time C
//! dependency). Struct layouts were checked against the libva C headers with a
//! C `sizeof`/`offsetof` program on 64-bit LP64; the unit tests at the bottom
//! assert the same sizes on the development machine.
//!
//! Only the types and constants used by the H.264 encoder/decoder and the
//! DMA-BUF import/export paths are defined here.

#![allow(non_camel_case_types, non_snake_case, clippy::upper_case_acronyms)]

use core::ffi::{c_int, c_void};

use sr_core::PixelFormat;

/// `VAStatus` (0 = success).
pub type VAStatus = c_int;
/// Opaque display handle.
pub type VADisplay = *mut c_void;
/// Generic VA object id.
pub type VAGenericID = u32;
/// `VAConfigID`.
pub type VAConfigID = VAGenericID;
/// `VAContextID`.
pub type VAContextID = VAGenericID;
/// `VASurfaceID`.
pub type VASurfaceID = VAGenericID;
/// `VABufferID`.
pub type VABufferID = VAGenericID;
/// `VAImageID`.
pub type VAImageID = VAGenericID;

/// `VA_INVALID_ID`.
pub const VA_INVALID_ID: u32 = 0xffff_ffff;
/// `VA_INVALID_SURFACE`.
pub const VA_INVALID_SURFACE: u32 = 0xffff_ffff;

// ---------------------------------------------------------------------------
// Status codes
// ---------------------------------------------------------------------------
/// Success.
pub const VA_STATUS_SUCCESS: VAStatus = 0x0000_0000;
/// Generic failure.
pub const VA_STATUS_ERROR_OPERATION_FAILED: VAStatus = 0x0000_0001;
/// Allocation failed.
pub const VA_STATUS_ERROR_ALLOCATION_FAILED: VAStatus = 0x0000_0002;
/// Invalid display.
pub const VA_STATUS_ERROR_INVALID_DISPLAY: VAStatus = 0x0000_0003;
/// Invalid config.
pub const VA_STATUS_ERROR_INVALID_CONFIG: VAStatus = 0x0000_0004;
/// Invalid context.
pub const VA_STATUS_ERROR_INVALID_CONTEXT: VAStatus = 0x0000_0005;
/// Invalid surface.
pub const VA_STATUS_ERROR_INVALID_SURFACE: VAStatus = 0x0000_0006;
/// Invalid buffer.
pub const VA_STATUS_ERROR_INVALID_BUFFER: VAStatus = 0x0000_0007;
/// Invalid image.
pub const VA_STATUS_ERROR_INVALID_IMAGE: VAStatus = 0x0000_0008;
/// Attribute not supported.
pub const VA_STATUS_ERROR_ATTR_NOT_SUPPORTED: VAStatus = 0x0000_000a;
/// Max number exceeded.
pub const VA_STATUS_ERROR_MAX_NUM_EXCEEDED: VAStatus = 0x0000_000b;
/// Unsupported profile.
pub const VA_STATUS_ERROR_UNSUPPORTED_PROFILE: VAStatus = 0x0000_000c;
/// Unsupported entrypoint.
pub const VA_STATUS_ERROR_UNSUPPORTED_ENTRYPOINT: VAStatus = 0x0000_000d;
/// Unsupported RT format.
pub const VA_STATUS_ERROR_UNSUPPORTED_RT_FORMAT: VAStatus = 0x0000_000e;
/// Unsupported buffer type.
pub const VA_STATUS_ERROR_UNSUPPORTED_BUFFERTYPE: VAStatus = 0x0000_000f;
/// Surface is busy.
pub const VA_STATUS_ERROR_SURFACE_BUSY: VAStatus = 0x0000_0010;
/// Flag not supported.
pub const VA_STATUS_ERROR_FLAG_NOT_SUPPORTED: VAStatus = 0x0000_0011;
/// Invalid parameter.
pub const VA_STATUS_ERROR_INVALID_PARAMETER: VAStatus = 0x0000_0012;
/// Resolution not supported.
pub const VA_STATUS_ERROR_RESOLUTION_NOT_SUPPORTED: VAStatus = 0x0000_0013;
/// Unimplemented.
pub const VA_STATUS_ERROR_UNIMPLEMENTED: VAStatus = 0x0000_0014;
/// Invalid image format.
pub const VA_STATUS_ERROR_INVALID_IMAGE_FORMAT: VAStatus = 0x0000_0016;
/// Decoding error.
pub const VA_STATUS_ERROR_DECODING_ERROR: VAStatus = 0x0000_0017;
/// Encoding error.
pub const VA_STATUS_ERROR_ENCODING_ERROR: VAStatus = 0x0000_0018;
/// Invalid value.
pub const VA_STATUS_ERROR_INVALID_VALUE: VAStatus = 0x0000_0019;
/// Unsupported memory type.
pub const VA_STATUS_ERROR_UNSUPPORTED_MEMORY_TYPE: VAStatus = 0x0000_0024;
/// Not enough buffer.
pub const VA_STATUS_ERROR_NOT_ENOUGH_BUFFER: VAStatus = 0x0000_0025;
/// Timed out.
pub const VA_STATUS_ERROR_TIMEDOUT: VAStatus = 0x0000_0026;
/// Unknown error.
pub const VA_STATUS_ERROR_UNKNOWN: VAStatus = -1;

/// Attribute value meaning "not supported".
pub const VA_ATTRIB_NOT_SUPPORTED: u32 = 0x8000_0000;

// ---------------------------------------------------------------------------
// Profiles, entrypoints, RT formats, rate control
// ---------------------------------------------------------------------------
/// `VAProfileH264Main`.
pub const VA_PROFILE_H264_MAIN: c_int = 6;
/// `VAProfileH264High`.
pub const VA_PROFILE_H264_HIGH: c_int = 7;
/// `VAProfileH264ConstrainedBaseline`.
pub const VA_PROFILE_H264_CONSTRAINED_BASELINE: c_int = 13;
/// `VAProfileHEVCMain`.
pub const VA_PROFILE_HEVC_MAIN: c_int = 17;
/// `VAProfileHEVCMain10`.
pub const VA_PROFILE_HEVC_MAIN10: c_int = 18;
/// `VAProfileAV1Profile0`.
pub const VA_PROFILE_AV1_PROFILE0: c_int = 32;

/// `VAEntrypointVLD` (decode).
pub const VA_ENTRYPOINT_VLD: c_int = 1;
/// `VAEntrypointEncSlice`.
pub const VA_ENTRYPOINT_ENC_SLICE: c_int = 6;
/// `VAEntrypointEncSliceLP` (low power encode).
pub const VA_ENTRYPOINT_ENC_SLICE_LP: c_int = 8;

/// `VA_RT_FORMAT_YUV420`.
pub const VA_RT_FORMAT_YUV420: u32 = 0x0000_0001;
/// `VA_RT_FORMAT_YUV420_10`.
pub const VA_RT_FORMAT_YUV420_10: u32 = 0x0000_0100;
/// `VA_RT_FORMAT_RGB32`.
pub const VA_RT_FORMAT_RGB32: u32 = 0x0001_0000;

/// `VA_RC_CBR` (constant bitrate).
pub const VA_RC_CBR: u32 = 0x0000_0002;

/// `VA_PROGRESSIVE`.
pub const VA_PROGRESSIVE: u32 = 0x1;

// ---------------------------------------------------------------------------
// Config attributes
// ---------------------------------------------------------------------------
pub const VA_CONFIG_ATTRIB_RT_FORMAT: c_int = 0;
pub const VA_CONFIG_ATTRIB_RATE_CONTROL: c_int = 5;
pub const VA_CONFIG_ATTRIB_ENC_PACKED_HEADERS: c_int = 10;
pub const VA_CONFIG_ATTRIB_ENC_MAX_REF_FRAMES: c_int = 13;
pub const VA_CONFIG_ATTRIB_ENC_MAX_SLICES: c_int = 14;
pub const VA_CONFIG_ATTRIB_ENC_SLICE_STRUCTURE: c_int = 15;
pub const VA_CONFIG_ATTRIB_MAX_PICTURE_WIDTH: c_int = 18;
pub const VA_CONFIG_ATTRIB_MAX_PICTURE_HEIGHT: c_int = 19;
pub const VA_CONFIG_ATTRIB_ENC_QUALITY_RANGE: c_int = 21;
pub const VA_CONFIG_ATTRIB_ENC_INTRA_REFRESH: c_int = 23;

/// `VA_ENC_PACKED_HEADER_NONE`.
pub const VA_ENC_PACKED_HEADER_NONE: u32 = 0x0000_0000;
/// `VA_ENC_PACKED_HEADER_SEQUENCE`.
pub const VA_ENC_PACKED_HEADER_SEQUENCE: u32 = 0x0000_0001;
/// `VA_ENC_PACKED_HEADER_PICTURE`.
pub const VA_ENC_PACKED_HEADER_PICTURE: u32 = 0x0000_0002;
/// `VA_ENC_PACKED_HEADER_SLICE`.
pub const VA_ENC_PACKED_HEADER_SLICE: u32 = 0x0000_0004;
/// `VA_ENC_PACKED_HEADER_RAW_DATA`.
pub const VA_ENC_PACKED_HEADER_RAW_DATA: u32 = 0x0000_0010;

// ---------------------------------------------------------------------------
// Buffer types
// ---------------------------------------------------------------------------
pub const VA_PICTURE_PARAMETER_BUFFER_TYPE: c_int = 0;
pub const VA_IQ_MATRIX_BUFFER_TYPE: c_int = 1;
pub const VA_SLICE_PARAMETER_BUFFER_TYPE: c_int = 4;
pub const VA_SLICE_DATA_BUFFER_TYPE: c_int = 5;
pub const VA_ENC_CODED_BUFFER_TYPE: c_int = 21;
pub const VA_ENC_SEQUENCE_PARAMETER_BUFFER_TYPE: c_int = 22;
pub const VA_ENC_PICTURE_PARAMETER_BUFFER_TYPE: c_int = 23;
pub const VA_ENC_SLICE_PARAMETER_BUFFER_TYPE: c_int = 24;
pub const VA_ENC_PACKED_HEADER_PARAMETER_BUFFER_TYPE: c_int = 25;
pub const VA_ENC_PACKED_HEADER_DATA_BUFFER_TYPE: c_int = 26;
pub const VA_ENC_MISC_PARAMETER_BUFFER_TYPE: c_int = 27;

/// `VAEncMiscParameterType` values.
pub const VA_ENC_MISC_TYPE_FRAME_RATE: u32 = 0;
pub const VA_ENC_MISC_TYPE_RATE_CONTROL: u32 = 1;
pub const VA_ENC_MISC_TYPE_MAX_SLICE_SIZE: u32 = 2;
pub const VA_ENC_MISC_TYPE_MAX_FRAME_SIZE: u32 = 4;
pub const VA_ENC_MISC_TYPE_HRD: u32 = 5;
pub const VA_ENC_MISC_TYPE_QUALITY_LEVEL: u32 = 6;

/// `VAEncPackedHeaderType` values.
pub const VA_ENC_PACKED_HEADER_SEQUENCE_TYPE: u32 = 1;
pub const VA_ENC_PACKED_HEADER_PICTURE_TYPE: u32 = 2;
pub const VA_ENC_PACKED_HEADER_SLICE_TYPE: u32 = 3;
pub const VA_ENC_PACKED_HEADER_RAW_TYPE: u32 = 4;

/// `VA_SLICE_DATA_FLAG_ALL`.
pub const VA_SLICE_DATA_FLAG_ALL: u32 = 0x00;

// ---------------------------------------------------------------------------
// Coded buffer status flags
// ---------------------------------------------------------------------------
pub const VA_CODED_BUF_STATUS_PICTURE_AVE_QP_MASK: u32 = 0xff;
pub const VA_CODED_BUF_STATUS_SLICE_OVERFLOW_MASK: u32 = 0x200;
pub const VA_CODED_BUF_STATUS_FRAME_SIZE_OVERFLOW: u32 = 0x1000;
pub const VA_CODED_BUF_STATUS_BAD_BITSTREAM: u32 = 0x8000;

// ---------------------------------------------------------------------------
// Surface attributes and DRM PRIME
// ---------------------------------------------------------------------------
pub const VA_SURFACE_ATTRIB_PIXEL_FORMAT: c_int = 1;
pub const VA_SURFACE_ATTRIB_MEMORY_TYPE: c_int = 6;
pub const VA_SURFACE_ATTRIB_EXTERNAL_BUFFER_DESCRIPTOR: c_int = 7;
pub const VA_SURFACE_ATTRIB_USAGE_HINT: c_int = 8;

pub const VA_SURFACE_ATTRIB_NOT_SUPPORTED: u32 = 0x0000_0000;
pub const VA_SURFACE_ATTRIB_GETTABLE: u32 = 0x0000_0001;
pub const VA_SURFACE_ATTRIB_SETTABLE: u32 = 0x0000_0002;

pub const VA_SURFACE_ATTRIB_MEM_TYPE_VA: u32 = 0x0000_0002;
pub const VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2: u32 = 0x4000_0000;

pub const VA_SURFACE_ATTRIB_USAGE_HINT_GENERIC: u32 = 0x0000_0000;
pub const VA_SURFACE_ATTRIB_USAGE_HINT_DECODER: u32 = 0x0000_0001;
pub const VA_SURFACE_ATTRIB_USAGE_HINT_ENCODER: u32 = 0x0000_0002;
pub const VA_SURFACE_ATTRIB_USAGE_HINT_EXPORT: u32 = 0x0000_0020;

pub const VA_EXPORT_SURFACE_READ_ONLY: u32 = 0x0001;
pub const VA_EXPORT_SURFACE_SEPARATE_LAYERS: u32 = 0x0004;

/// `VAGenericValueTypeInteger`.
pub const VA_GENERIC_VALUE_TYPE_INTEGER: c_int = 1;
/// `VAGenericValueTypePointer`.
pub const VA_GENERIC_VALUE_TYPE_POINTER: c_int = 3;

/// `VA_FOURCC` four-character codes.
pub const VA_FOURCC_NV12: u32 = 0x3231_564e;
pub const VA_FOURCC_NV21: u32 = 0x3132_564e;
pub const VA_FOURCC_P010: u32 = 0x3031_3050;
pub const VA_FOURCC_I420: u32 = 0x3032_3449;
pub const VA_FOURCC_YV12: u32 = 0x3231_5659;
pub const VA_FOURCC_R8: u32 = 0x2020_3852;
pub const VA_FOURCC_GR88: u32 = 0x3838_5247;

// ---------------------------------------------------------------------------
// DRM (kernel) fourccs used for DMA-BUF import/export. These are the
// `DRM_FORMAT_*` values from <drm/drm_fourcc.h>, not the VA fourccs above.
// ---------------------------------------------------------------------------
pub const DRM_FORMAT_XRGB8888: u32 = 0x34325258; // 'XR24'
pub const DRM_FORMAT_ARGB8888: u32 = 0x34325241; // 'AR24'
pub const DRM_FORMAT_XBGR8888: u32 = 0x34324758; // 'XB24'
pub const DRM_FORMAT_ABGR8888: u32 = 0x34324741; // 'AB24'
pub const DRM_FORMAT_NV12: u32 = 0x3231564e; // 'NV12'
pub const DRM_FORMAT_P010: u32 = 0x30313050; // 'P010'

// ---------------------------------------------------------------------------
// Structs
// ---------------------------------------------------------------------------

/// `VAGenericValue`: a tagged union, 16 bytes on LP64.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VAGenericValue {
    pub type_: c_int,
    pub value: VAGenericValueUnion,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union VAGenericValueUnion {
    pub i: i32,
    pub f: f32,
    pub p: *mut c_void,
    pub func: Option<unsafe extern "C" fn()>,
}

/// `VASurfaceAttrib`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VASurfaceAttrib {
    pub type_: c_int,
    pub flags: u32,
    pub value: VAGenericValue,
}

impl VASurfaceAttrib {
    /// Integer-valued attribute.
    pub fn int(type_: c_int, value: i32) -> Self {
        VASurfaceAttrib {
            type_,
            flags: VA_SURFACE_ATTRIB_SETTABLE,
            value: VAGenericValue {
                type_: VA_GENERIC_VALUE_TYPE_INTEGER,
                value: VAGenericValueUnion { i: value },
            },
        }
    }

    /// Pointer-valued attribute.
    pub fn ptr(type_: c_int, value: *mut c_void) -> Self {
        VASurfaceAttrib {
            type_,
            flags: VA_SURFACE_ATTRIB_SETTABLE,
            value: VAGenericValue {
                type_: VA_GENERIC_VALUE_TYPE_POINTER,
                value: VAGenericValueUnion { p: value },
            },
        }
    }
}

/// `VAConfigAttrib`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct VAConfigAttrib {
    pub type_: c_int,
    pub value: u32,
}

/// One DRM PRIME object.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct VADRMPRIMEObject {
    pub fd: c_int,
    pub size: u32,
    pub drm_format_modifier: u64,
}

/// One DRM PRIME layer.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct VADRMPRIMELayer {
    pub drm_format: u32,
    pub num_planes: u32,
    pub object_index: [u32; 4],
    pub offset: [u32; 4],
    pub pitch: [u32; 4],
}

/// `VADRMPRIMESurfaceDescriptor` (DRM PRIME 2).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VADRMPRIMESurfaceDescriptor {
    pub fourcc: u32,
    pub width: u32,
    pub height: u32,
    pub num_objects: u32,
    pub objects: [VADRMPRIMEObject; 4],
    pub num_layers: u32,
    pub layers: [VADRMPRIMELayer; 4],
}

impl Default for VADRMPRIMESurfaceDescriptor {
    fn default() -> Self {
        // SAFETY: all fields are plain integers / arrays of plain structs.
        unsafe { core::mem::zeroed() }
    }
}

/// `VAPictureH264`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct VAPictureH264 {
    pub picture_id: VASurfaceID,
    pub frame_idx: u32,
    pub flags: u32,
    pub TopFieldOrderCnt: i32,
    pub BottomFieldOrderCnt: i32,
    pub va_reserved: [u32; 4],
}

impl VAPictureH264 {
    /// Invalid picture entry.
    pub fn invalid() -> Self {
        VAPictureH264 {
            picture_id: VA_INVALID_SURFACE,
            flags: VA_PICTURE_H264_INVALID,
            ..Default::default()
        }
    }
}

/// `VA_PICTURE_H264_INVALID`.
pub const VA_PICTURE_H264_INVALID: u32 = 0x0000_0001;
/// `VA_PICTURE_H264_SHORT_TERM_REFERENCE`.
pub const VA_PICTURE_H264_SHORT_TERM_REFERENCE: u32 = 0x0000_0008;

/// `VAPictureParameterBufferH264` (decoder input).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VAPictureParameterBufferH264 {
    pub CurrPic: VAPictureH264,
    pub ReferenceFrames: [VAPictureH264; 16],
    pub picture_width_in_mbs_minus1: u16,
    pub picture_height_in_mbs_minus1: u16,
    pub bit_depth_luma_minus8: u8,
    pub bit_depth_chroma_minus8: u8,
    pub num_ref_frames: u8,
    pub seq_fields: u32,
    pub num_slice_groups_minus1: u8,
    pub slice_group_map_type: u8,
    pub slice_group_change_rate_minus1: u16,
    pub pic_init_qp_minus26: i8,
    pub pic_init_qs_minus26: i8,
    pub chroma_qp_index_offset: i8,
    pub second_chroma_qp_index_offset: i8,
    pub pic_fields: u32,
    pub frame_num: u16,
    pub va_reserved: [u32; 8],
}

impl Default for VAPictureParameterBufferH264 {
    fn default() -> Self {
        // SAFETY: plain old data with no invalid bit patterns.
        unsafe { core::mem::zeroed() }
    }
}

// Bit helpers for the H.264 decoder parameter buffers.
/// Build `VAPictureParameterBufferH264::seq_fields`.
#[allow(clippy::too_many_arguments)]
pub fn h264_seq_fields(
    chroma_format_idc: u32,
    separate_colour_plane: bool,
    gaps_allowed: bool,
    frame_mbs_only: bool,
    mb_adaptive: bool,
    direct_8x8: bool,
    log2_max_frame_num_minus4: u32,
    pic_order_cnt_type: u32,
    log2_max_poc_lsb_minus4: u32,
    delta_pic_order_always_zero: bool,
) -> u32 {
    (chroma_format_idc & 3)
        | ((separate_colour_plane as u32) << 2)
        | ((gaps_allowed as u32) << 3)
        | ((frame_mbs_only as u32) << 4)
        | ((mb_adaptive as u32) << 5)
        | ((direct_8x8 as u32) << 6)
        | ((log2_max_frame_num_minus4 & 0xf) << 8)
        | ((pic_order_cnt_type & 3) << 12)
        | ((log2_max_poc_lsb_minus4 & 0xf) << 14)
        | ((delta_pic_order_always_zero as u32) << 18)
}

/// Build `VAPictureParameterBufferH264::pic_fields`.
#[allow(clippy::too_many_arguments)]
pub fn h264_pic_fields(
    entropy_coding_mode: bool,
    weighted_pred: bool,
    weighted_bipred_idc: u32,
    transform_8x8_mode: bool,
    field_pic: bool,
    constrained_intra_pred: bool,
    pic_order_present: bool,
    deblocking_filter_control_present: bool,
    redundant_pic_cnt_present: bool,
    reference_pic: bool,
) -> u32 {
    (entropy_coding_mode as u32)
        | ((weighted_pred as u32) << 1)
        | ((weighted_bipred_idc & 3) << 2)
        | ((transform_8x8_mode as u32) << 4)
        | ((field_pic as u32) << 5)
        | ((constrained_intra_pred as u32) << 6)
        | ((pic_order_present as u32) << 7)
        | ((deblocking_filter_control_present as u32) << 8)
        | ((redundant_pic_cnt_present as u32) << 9)
        | ((reference_pic as u32) << 10)
}

/// `VAIQMatrixBufferH264` (flat default scaling lists).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VAIQMatrixBufferH264 {
    pub ScalingList4x4: [[u8; 16]; 6],
    pub ScalingList8x8: [[u8; 64]; 2],
    pub va_reserved: [u32; 4],
}

impl Default for VAIQMatrixBufferH264 {
    fn default() -> Self {
        VAIQMatrixBufferH264 {
            ScalingList4x4: [[16u8; 16]; 6],
            ScalingList8x8: [[16u8; 64]; 2],
            va_reserved: [0; 4],
        }
    }
}

/// `VASliceParameterBufferH264` (decoder input).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VASliceParameterBufferH264 {
    pub slice_data_size: u32,
    pub slice_data_offset: u32,
    pub slice_data_flag: u32,
    pub slice_data_bit_offset: u16,
    pub first_mb_in_slice: u16,
    pub slice_type: u8,
    pub direct_spatial_mv_pred_flag: u8,
    pub num_ref_idx_l0_active_minus1: u8,
    pub num_ref_idx_l1_active_minus1: u8,
    pub cabac_init_idc: u8,
    pub slice_qp_delta: i8,
    pub disable_deblocking_filter_idc: u8,
    pub slice_alpha_c0_offset_div2: i8,
    pub slice_beta_offset_div2: i8,
    pub RefPicList0: [VAPictureH264; 32],
    pub RefPicList1: [VAPictureH264; 32],
    pub luma_log2_weight_denom: u8,
    pub chroma_log2_weight_denom: u8,
    pub luma_weight_l0_flag: u8,
    pub luma_weight_l0: [i16; 32],
    pub luma_offset_l0: [i16; 32],
    pub chroma_weight_l0_flag: u8,
    pub chroma_weight_l0: [[i16; 2]; 32],
    pub chroma_offset_l0: [[i16; 2]; 32],
    pub luma_weight_l1_flag: u8,
    pub luma_weight_l1: [i16; 32],
    pub luma_offset_l1: [i16; 32],
    pub chroma_weight_l1_flag: u8,
    pub chroma_weight_l1: [[i16; 2]; 32],
    pub chroma_offset_l1: [[i16; 2]; 32],
    pub va_reserved: [u32; 4],
}

impl Default for VASliceParameterBufferH264 {
    fn default() -> Self {
        // SAFETY: plain old data with no invalid bit patterns.
        unsafe { core::mem::zeroed() }
    }
}

/// `VAEncSequenceParameterBufferH264`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VAEncSequenceParameterBufferH264 {
    pub seq_parameter_set_id: u8,
    pub level_idc: u8,
    pub intra_period: u32,
    pub intra_idr_period: u32,
    pub ip_period: u32,
    pub bits_per_second: u32,
    pub max_num_ref_frames: u32,
    pub picture_width_in_mbs: u16,
    pub picture_height_in_mbs: u16,
    pub seq_fields: u32,
    pub bit_depth_luma_minus8: u8,
    pub bit_depth_chroma_minus8: u8,
    pub num_ref_frames_in_pic_order_cnt_cycle: u8,
    pub offset_for_non_ref_pic: i32,
    pub offset_for_top_to_bottom_field: i32,
    pub offset_for_ref_frame: [i32; 256],
    pub frame_cropping_flag: u8,
    pub frame_crop_left_offset: u32,
    pub frame_crop_right_offset: u32,
    pub frame_crop_top_offset: u32,
    pub frame_crop_bottom_offset: u32,
    pub vui_parameters_present_flag: u8,
    pub vui_fields: u32,
    pub aspect_ratio_idc: u8,
    pub sar_width: u32,
    pub sar_height: u32,
    pub num_units_in_tick: u32,
    pub time_scale: u32,
    pub va_reserved: [u32; 4],
}

impl Default for VAEncSequenceParameterBufferH264 {
    fn default() -> Self {
        // SAFETY: plain old data with no invalid bit patterns.
        unsafe { core::mem::zeroed() }
    }
}

/// Build `VAEncSequenceParameterBufferH264::seq_fields`.
#[allow(clippy::too_many_arguments)]
pub fn enc_h264_seq_fields(
    chroma_format_idc: u32,
    frame_mbs_only: bool,
    mb_adaptive_frame_field: bool,
    seq_scaling_matrix_present: bool,
    direct_8x8: bool,
    log2_max_frame_num_minus4: u32,
    pic_order_cnt_type: u32,
    log2_max_poc_lsb_minus4: u32,
    delta_pic_order_always_zero: bool,
) -> u32 {
    (chroma_format_idc & 3)
        | ((frame_mbs_only as u32) << 2)
        | ((mb_adaptive_frame_field as u32) << 3)
        | ((seq_scaling_matrix_present as u32) << 4)
        | ((direct_8x8 as u32) << 5)
        | ((log2_max_frame_num_minus4 & 0xf) << 6)
        | ((pic_order_cnt_type & 3) << 10)
        | ((log2_max_poc_lsb_minus4 & 0xf) << 12)
        | ((delta_pic_order_always_zero as u32) << 16)
}

/// Build `VAEncSequenceParameterBufferH264::vui_fields`.
#[allow(clippy::too_many_arguments)]
pub fn enc_h264_vui_fields(
    aspect_ratio_info_present: bool,
    timing_info_present: bool,
    bitstream_restriction: bool,
    log2_max_mv_length_horizontal: u32,
    log2_max_mv_length_vertical: u32,
    fixed_frame_rate: bool,
    low_delay_hrd: bool,
    motion_vectors_over_pic_boundaries: bool,
) -> u32 {
    (aspect_ratio_info_present as u32)
        | ((timing_info_present as u32) << 1)
        | ((bitstream_restriction as u32) << 2)
        | ((log2_max_mv_length_horizontal & 0x1f) << 3)
        | ((log2_max_mv_length_vertical & 0x1f) << 8)
        | ((fixed_frame_rate as u32) << 13)
        | ((low_delay_hrd as u32) << 14)
        | ((motion_vectors_over_pic_boundaries as u32) << 15)
}

/// `VAEncPictureParameterBufferH264`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VAEncPictureParameterBufferH264 {
    pub CurrPic: VAPictureH264,
    pub ReferenceFrames: [VAPictureH264; 16],
    pub coded_buf: VABufferID,
    pub pic_parameter_set_id: u8,
    pub seq_parameter_set_id: u8,
    pub last_picture: u8,
    pub frame_num: u16,
    pub pic_init_qp: u8,
    pub num_ref_idx_l0_active_minus1: u8,
    pub num_ref_idx_l1_active_minus1: u8,
    pub chroma_qp_index_offset: i8,
    pub second_chroma_qp_index_offset: i8,
    pub pic_fields: u32,
    pub va_reserved: [u32; 4],
}

impl Default for VAEncPictureParameterBufferH264 {
    fn default() -> Self {
        // SAFETY: plain old data with no invalid bit patterns.
        unsafe { core::mem::zeroed() }
    }
}

/// Build `VAEncPictureParameterBufferH264::pic_fields`.
#[allow(clippy::too_many_arguments)]
pub fn enc_h264_pic_fields(
    idr_pic_flag: bool,
    reference_pic_flag: u32,
    entropy_coding_mode: bool,
    weighted_pred: bool,
    weighted_bipred_idc: u32,
    constrained_intra_pred: bool,
    transform_8x8_mode: bool,
    deblocking_filter_control_present: bool,
    redundant_pic_cnt_present: bool,
    pic_order_present: bool,
    pic_scaling_matrix_present: bool,
) -> u32 {
    (idr_pic_flag as u32)
        | ((reference_pic_flag & 3) << 1)
        | ((entropy_coding_mode as u32) << 3)
        | ((weighted_pred as u32) << 4)
        | ((weighted_bipred_idc & 3) << 5)
        | ((constrained_intra_pred as u32) << 7)
        | ((transform_8x8_mode as u32) << 8)
        | ((deblocking_filter_control_present as u32) << 9)
        | ((redundant_pic_cnt_present as u32) << 10)
        | ((pic_order_present as u32) << 11)
        | ((pic_scaling_matrix_present as u32) << 12)
}

/// `VAEncSliceParameterBufferH264`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VAEncSliceParameterBufferH264 {
    pub macroblock_address: u32,
    pub num_macroblocks: u32,
    pub macroblock_info: VABufferID,
    pub slice_type: u8,
    pub pic_parameter_set_id: u8,
    pub idr_pic_id: u16,
    pub pic_order_cnt_lsb: u16,
    pub delta_pic_order_cnt_bottom: i32,
    pub delta_pic_order_cnt: [i32; 2],
    pub direct_spatial_mv_pred_flag: u8,
    pub num_ref_idx_active_override_flag: u8,
    pub num_ref_idx_l0_active_minus1: u8,
    pub num_ref_idx_l1_active_minus1: u8,
    pub RefPicList0: [VAPictureH264; 32],
    pub RefPicList1: [VAPictureH264; 32],
    pub luma_log2_weight_denom: u8,
    pub chroma_log2_weight_denom: u8,
    pub luma_weight_l0_flag: u8,
    pub luma_weight_l0: [i16; 32],
    pub luma_offset_l0: [i16; 32],
    pub chroma_weight_l0_flag: u8,
    pub chroma_weight_l0: [[i16; 2]; 32],
    pub chroma_offset_l0: [[i16; 2]; 32],
    pub luma_weight_l1_flag: u8,
    pub luma_weight_l1: [i16; 32],
    pub luma_offset_l1: [i16; 32],
    pub chroma_weight_l1_flag: u8,
    pub chroma_weight_l1: [[i16; 2]; 32],
    pub chroma_offset_l1: [[i16; 2]; 32],
    pub cabac_init_idc: u8,
    pub slice_qp_delta: i8,
    pub disable_deblocking_filter_idc: u8,
    pub slice_alpha_c0_offset_div2: i8,
    pub slice_beta_offset_div2: i8,
    pub va_reserved: [u32; 4],
}

impl Default for VAEncSliceParameterBufferH264 {
    fn default() -> Self {
        // SAFETY: plain old data with no invalid bit patterns.
        unsafe { core::mem::zeroed() }
    }
}

/// `VAEncPackedHeaderParameterBuffer`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VAEncPackedHeaderParameterBuffer {
    pub type_: u32,
    pub bit_length: u32,
    pub has_emulation_bytes: u8,
    pub va_reserved: [u32; 4],
}

impl Default for VAEncPackedHeaderParameterBuffer {
    fn default() -> Self {
        // SAFETY: plain old data with no invalid bit patterns.
        unsafe { core::mem::zeroed() }
    }
}

/// `VAEncMiscParameterBuffer` (flexible array header).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VAEncMiscParameterBuffer {
    pub type_: u32,
}

/// `VAEncMiscParameterRateControl`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VAEncMiscParameterRateControl {
    pub bits_per_second: u32,
    pub target_percentage: u32,
    pub window_size: u32,
    pub initial_qp: u32,
    pub min_qp: u32,
    pub basic_unit_size: u32,
    pub rc_flags: u32,
    pub ICQ_quality_factor: u32,
    pub max_qp: u32,
    pub quality_factor: u32,
    pub target_frame_size: u32,
    pub va_reserved: [u32; 4],
}

impl Default for VAEncMiscParameterRateControl {
    fn default() -> Self {
        // SAFETY: plain old data with no invalid bit patterns.
        unsafe { core::mem::zeroed() }
    }
}

/// Build `VAEncMiscParameterRateControl::rc_flags`.
pub fn rc_flags(
    reset: bool,
    disable_frame_skip: bool,
    disable_bit_stuffing: bool,
    mb_rate_control: u32,
    temporal_id: u32,
) -> u32 {
    (reset as u32)
        | ((disable_frame_skip as u32) << 1)
        | ((disable_bit_stuffing as u32) << 2)
        | ((mb_rate_control & 0xf) << 3)
        | ((temporal_id & 0xff) << 7)
}

/// `VAEncMiscParameterFrameRate`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VAEncMiscParameterFrameRate {
    pub framerate: u32,
    pub framerate_flags: u32,
    pub va_reserved: [u32; 4],
}

impl Default for VAEncMiscParameterFrameRate {
    fn default() -> Self {
        // SAFETY: plain old data with no invalid bit patterns.
        unsafe { core::mem::zeroed() }
    }
}

/// `VAEncMiscParameterHRD`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VAEncMiscParameterHRD {
    pub initial_buffer_fullness: u32,
    pub buffer_size: u32,
    pub va_reserved: [u32; 4],
}

impl Default for VAEncMiscParameterHRD {
    fn default() -> Self {
        // SAFETY: plain old data with no invalid bit patterns.
        unsafe { core::mem::zeroed() }
    }
}

/// `VAEncMiscParameterBufferQualityLevel`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VAEncMiscParameterBufferQualityLevel {
    pub quality_level: u32,
    pub va_reserved: [u32; 4],
}

impl Default for VAEncMiscParameterBufferQualityLevel {
    fn default() -> Self {
        // SAFETY: plain old data with no invalid bit patterns.
        unsafe { core::mem::zeroed() }
    }
}

/// `VAEncMiscParameterMaxSliceSize`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VAEncMiscParameterMaxSliceSize {
    pub max_slice_size: u32,
    pub va_reserved: [u32; 4],
}

impl Default for VAEncMiscParameterMaxSliceSize {
    fn default() -> Self {
        // SAFETY: plain old data with no invalid bit patterns.
        unsafe { core::mem::zeroed() }
    }
}

/// `VAImageFormat`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VAImageFormat {
    pub fourcc: u32,
    pub byte_order: u32,
    pub bits_per_pixel: u32,
    pub depth: u32,
    pub red_mask: u32,
    pub green_mask: u32,
    pub blue_mask: u32,
    pub alpha_mask: u32,
    pub va_reserved: [u32; 4],
}

impl Default for VAImageFormat {
    fn default() -> Self {
        // SAFETY: plain old data with no invalid bit patterns.
        unsafe { core::mem::zeroed() }
    }
}

/// `VAImage`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VAImage {
    pub image_id: VAImageID,
    pub format: VAImageFormat,
    pub buf: VABufferID,
    pub width: u16,
    pub height: u16,
    pub data_size: u32,
    pub num_planes: u32,
    pub pitches: [u32; 3],
    pub offsets: [u32; 3],
    pub num_palette_entries: i32,
    pub entry_bytes: i32,
    pub component_order: [i8; 4],
    pub va_reserved: [u32; 4],
}

impl Default for VAImage {
    fn default() -> Self {
        // SAFETY: plain old data with no invalid bit patterns.
        unsafe { core::mem::zeroed() }
    }
}

/// `VACodedBufferSegment`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VACodedBufferSegment {
    pub size: u32,
    pub bit_offset: u32,
    pub status: u32,
    pub reserved: u32,
    pub buf: *mut c_void,
    pub next: *mut VACodedBufferSegment,
    pub va_reserved: [u32; 4],
}

/// Map an `sr_core::PixelFormat` to its DRM (kernel) fourcc.
///
/// Used by the DMA-BUF import path (`VaDisplay::import_dmabuf`).
pub fn drm_fourcc_for_pixel_format(pf: PixelFormat) -> u32 {
    match pf {
        PixelFormat::Bgra8 => DRM_FORMAT_XRGB8888,
        PixelFormat::Nv12 => DRM_FORMAT_NV12,
        PixelFormat::P010 => DRM_FORMAT_P010,
    }
}

/// Map an `sr_core::PixelFormat` to the VA-API render-target format used when
/// importing a DMA-BUF surface.
pub fn va_rt_format_for_pixel_format(pf: PixelFormat) -> u32 {
    match pf {
        PixelFormat::Bgra8 => VA_RT_FORMAT_RGB32,
        PixelFormat::Nv12 => VA_RT_FORMAT_YUV420,
        PixelFormat::P010 => VA_RT_FORMAT_YUV420_10,
    }
}

/// Map a DRM (kernel) fourcc back to an `sr_core::PixelFormat`, if known.
pub fn pixel_format_for_drm_fourcc(fourcc: u32) -> Option<PixelFormat> {
    match fourcc {
        DRM_FORMAT_XRGB8888 | DRM_FORMAT_ARGB8888 | DRM_FORMAT_XBGR8888 | DRM_FORMAT_ABGR8888 => {
            Some(PixelFormat::Bgra8)
        }
        DRM_FORMAT_NV12 => Some(PixelFormat::Nv12),
        DRM_FORMAT_P010 => Some(PixelFormat::P010),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{offset_of, size_of};

    #[test]
    fn struct_sizes_match_c_headers() {
        assert_eq!(size_of::<VAGenericValue>(), 16);
        assert_eq!(size_of::<VASurfaceAttrib>(), 24);
        assert_eq!(size_of::<VAConfigAttrib>(), 8);
        assert_eq!(size_of::<VADRMPRIMESurfaceDescriptor>(), 312);
        assert_eq!(size_of::<VAPictureH264>(), 36);
        assert_eq!(size_of::<VAPictureParameterBufferH264>(), 672);
        assert_eq!(size_of::<VAIQMatrixBufferH264>(), 240);
        assert_eq!(size_of::<VASliceParameterBufferH264>(), 3128);
        assert_eq!(size_of::<VAEncSequenceParameterBufferH264>(), 1132);
        assert_eq!(size_of::<VAEncPictureParameterBufferH264>(), 648);
        assert_eq!(size_of::<VAEncSliceParameterBufferH264>(), 3140);
        assert_eq!(size_of::<VAEncPackedHeaderParameterBuffer>(), 28);
        assert_eq!(size_of::<VAEncMiscParameterBuffer>(), 4);
        assert_eq!(size_of::<VAEncMiscParameterRateControl>(), 60);
        assert_eq!(size_of::<VAEncMiscParameterFrameRate>(), 24);
        assert_eq!(size_of::<VAEncMiscParameterHRD>(), 24);
        assert_eq!(size_of::<VAEncMiscParameterBufferQualityLevel>(), 20);
        assert_eq!(size_of::<VAEncMiscParameterMaxSliceSize>(), 20);
        assert_eq!(size_of::<VAImageFormat>(), 48);
        assert_eq!(size_of::<VAImage>(), 120);
        assert_eq!(size_of::<VACodedBufferSegment>(), 48);
    }

    #[test]
    fn struct_offsets_match_c_headers() {
        assert_eq!(offset_of!(VASliceParameterBufferH264, cabac_init_idc), 20);
        assert_eq!(offset_of!(VASliceParameterBufferH264, RefPicList0), 28);
        assert_eq!(
            offset_of!(VASliceParameterBufferH264, chroma_weight_l0),
            2466
        );
        assert_eq!(offset_of!(VAEncPictureParameterBufferH264, coded_buf), 612);
        assert_eq!(offset_of!(VAEncPictureParameterBufferH264, pic_fields), 628);
        assert_eq!(
            offset_of!(VAEncPictureParameterBufferH264, va_reserved),
            632
        );
        assert_eq!(
            offset_of!(VAEncSequenceParameterBufferH264, offset_for_ref_frame),
            44
        );
        assert_eq!(
            offset_of!(VAEncSequenceParameterBufferH264, frame_cropping_flag),
            1068
        );
        assert_eq!(
            offset_of!(VAEncSequenceParameterBufferH264, vui_fields),
            1092
        );
        assert_eq!(
            offset_of!(VAEncSequenceParameterBufferH264, va_reserved),
            1116
        );
        assert_eq!(offset_of!(VAEncSliceParameterBufferH264, RefPicList0), 36);
        assert_eq!(
            offset_of!(VAEncSliceParameterBufferH264, cabac_init_idc),
            3118
        );
        assert_eq!(offset_of!(VAEncSliceParameterBufferH264, va_reserved), 3124);
        assert_eq!(offset_of!(VAEncMiscParameterRateControl, rc_flags), 24);
        assert_eq!(offset_of!(VAEncMiscParameterRateControl, va_reserved), 44);
        assert_eq!(offset_of!(VAPictureParameterBufferH264, seq_fields), 620);
        assert_eq!(offset_of!(VAPictureParameterBufferH264, frame_num), 636);
        assert_eq!(offset_of!(VAPictureParameterBufferH264, va_reserved), 640);
        assert_eq!(offset_of!(VAImage, pitches), 68);
        assert_eq!(offset_of!(VAImage, va_reserved), 104);
        assert_eq!(offset_of!(VACodedBufferSegment, buf), 16);
    }

    #[test]
    fn drm_fourcc_roundtrips_to_pixel_format() {
        assert_eq!(
            pixel_format_for_drm_fourcc(DRM_FORMAT_XRGB8888),
            Some(PixelFormat::Bgra8)
        );
        assert_eq!(
            pixel_format_for_drm_fourcc(DRM_FORMAT_NV12),
            Some(PixelFormat::Nv12)
        );
        assert_eq!(
            pixel_format_for_drm_fourcc(DRM_FORMAT_P010),
            Some(PixelFormat::P010)
        );
        assert_eq!(pixel_format_for_drm_fourcc(0xDEAD_BEEF), None);
    }

    #[test]
    fn pixel_format_maps_to_drm_and_rt_format() {
        assert_eq!(
            drm_fourcc_for_pixel_format(PixelFormat::Bgra8),
            DRM_FORMAT_XRGB8888
        );
        assert_eq!(
            va_rt_format_for_pixel_format(PixelFormat::Bgra8),
            VA_RT_FORMAT_RGB32
        );
        assert_eq!(
            drm_fourcc_for_pixel_format(PixelFormat::Nv12),
            DRM_FORMAT_NV12
        );
        assert_eq!(
            va_rt_format_for_pixel_format(PixelFormat::Nv12),
            VA_RT_FORMAT_YUV420
        );
        assert_eq!(
            drm_fourcc_for_pixel_format(PixelFormat::P010),
            DRM_FORMAT_P010
        );
        assert_eq!(
            va_rt_format_for_pixel_format(PixelFormat::P010),
            VA_RT_FORMAT_YUV420_10
        );
    }

    #[test]
    fn bitfield_builders_match_header_layout() {
        let seq = h264_seq_fields(1, false, false, true, false, true, 0, 2, 0, false);
        assert_eq!(seq & 3, 1);
        assert_eq!((seq >> 4) & 1, 1, "frame_mbs_only_flag");
        assert_eq!((seq >> 6) & 1, 1, "direct_8x8_inference_flag");
        assert_eq!((seq >> 12) & 3, 2, "pic_order_cnt_type");
        let pic = h264_pic_fields(
            true, false, 0, false, false, false, false, true, false, true,
        );
        assert_eq!(pic & 1, 1, "entropy_coding_mode_flag");
        assert_eq!((pic >> 8) & 1, 1, "deblocking_filter_control_present_flag");
        assert_eq!((pic >> 10) & 1, 1, "reference_pic_flag");
        let enc_seq = enc_h264_seq_fields(1, true, false, false, true, 0, 2, 0, false);
        assert_eq!(enc_seq & 3, 1);
        assert_eq!((enc_seq >> 2) & 1, 1);
        assert_eq!((enc_seq >> 5) & 1, 1);
        assert_eq!((enc_seq >> 10) & 3, 2);
        let vui = enc_h264_vui_fields(false, true, true, 16, 16, true, true, true);
        assert_eq!((vui >> 1) & 1, 1);
        assert_eq!((vui >> 2) & 1, 1);
        assert_eq!((vui >> 3) & 0x1f, 16);
        assert_eq!((vui >> 8) & 0x1f, 16);
        assert_eq!((vui >> 13) & 1, 1);
        let enc_pic = enc_h264_pic_fields(
            true, 1, true, false, 0, false, false, true, false, false, false,
        );
        assert_eq!(enc_pic & 1, 1, "idr_pic_flag");
        assert_eq!((enc_pic >> 1) & 3, 1, "reference_pic_flag");
        assert_eq!((enc_pic >> 3) & 1, 1, "entropy_coding_mode_flag");
        assert_eq!(
            (enc_pic >> 9) & 1,
            1,
            "deblocking_filter_control_present_flag"
        );
        let flags = rc_flags(false, true, true, 0, 0);
        assert_eq!((flags >> 1) & 1, 1);
        assert_eq!((flags >> 2) & 1, 1);
    }
}
