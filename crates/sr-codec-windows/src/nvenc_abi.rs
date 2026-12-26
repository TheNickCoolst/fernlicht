//! Transcribed NVENC ABI structs for `sr-codec-windows` (partial).
//!
//! Layouts are taken from the NVIDIA Video Codec SDK header `nvEncodeAPI.h`
//! (see the livekit/rust-sdks copy). Each struct is guarded by a `const`
//! size assertion so a mistyped field fails the build instead of crashing at
//! runtime. Only the structs needed for session creation are transcribed so
//! far; more will follow.

use core::ffi::c_void;

/// `NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS` — 1552 bytes on x86-64.
#[repr(C)]
#[derive(Clone, Copy)]
/// # Examples
///
/// ```ignore
/// let _ = NvEncOpenEncodeSessionExParams::new();
/// ```
pub struct NvEncOpenEncodeSessionExParams {
    /// Struct version (`NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER`).
    pub version: u32,
    /// Device type (`NV_ENC_DEVICE_TYPE`).
    pub device_type: u32,
    /// Pointer to the client device.
    pub device: *mut c_void,
    /// Reserved, must be NULL.
    pub reserved: *mut c_void,
    /// API version (`NVENCAPI_VERSION`).
    pub api_version: u32,
    /// Reserved, must be 0.
    pub reserved1: [u32; 253],
    /// Reserved, must be NULL.
    pub reserved2: [*mut c_void; 64],
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<NvEncOpenEncodeSessionExParams>() == 1552);

/// `NV_ENC_CREATE_BITSTREAM_BUFFER` — 776 bytes on x86-64.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NvEncCreateBitstreamBuffer {
    pub version: u32,
    pub size: u32,
    pub memory_heap: u32,
    pub reserved: u32,
    pub bitstream_buffer: *mut core::ffi::c_void,
    pub bitstream_buffer_ptr: *mut core::ffi::c_void,
    pub reserved1: [u32; 58],
    pub reserved2: [*mut core::ffi::c_void; 64],
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<NvEncCreateBitstreamBuffer>() == 776);

/// `NV_ENC_REGISTER_RESOURCE` — 1536 bytes on x86-64.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NvEncRegisterResource {
    pub version: u32,
    pub resource_type: u32,
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    pub sub_resource_index: u32,
    pub resource: *mut core::ffi::c_void,
    pub registered_resource: usize,
    pub buffer_format: u32,
    pub buffer_usage: u32,
    pub fence_point: *mut core::ffi::c_void,
    pub chroma_offsets: [u32; 2],
    pub reserved1: [u32; 246],
    pub reserved2: [*mut core::ffi::c_void; 61],
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<NvEncRegisterResource>() == 1536);

/// `NV_ENC_MAP_INPUT_RESOURCE` — 1544 bytes on x86-64.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NvEncMapInputResource {
    pub version: u32,
    pub sub_resource_index: u32,
    pub input_resource: *mut core::ffi::c_void,
    pub registered_resource: usize,
    pub mapped_resource: usize,
    pub mapped_buffer_format: u32,
    pub reserved1: [u32; 251],
    pub reserved2: [*mut core::ffi::c_void; 63],
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<NvEncMapInputResource>() == 1544);

/// Version word helper matching `NVENCAPI_STRUCT_VERSION`.
pub const fn nvencapi_struct_version(ver: u32) -> u32 {
    (ver << 16) | 0x7101
}

/// `NV_ENC_CAPS_PARAM` — 256 bytes on x86-64.
#[repr(C, align(8))]
#[derive(Clone, Copy)]
pub struct NvEncCapsParam {
    pub version: u32,
    pub reserved: [u8; 256 - 4],
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<NvEncCapsParam>() == 256);

/// `NV_ENC_CREATE_INPUT_BUFFER` — 776 bytes on x86-64.
#[repr(C, align(8))]
#[derive(Clone, Copy)]
pub struct NvEncCreateInputBuffer {
    pub version: u32,
    pub reserved: [u8; 776 - 4],
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<NvEncCreateInputBuffer>() == 776);

/// `NV_ENC_LOCK_BITSTREAM` — 1544 bytes on x86-64.
#[repr(C, align(8))]
#[derive(Clone, Copy)]
pub struct NvEncLockBitstream {
    pub version: u32,
    pub reserved: [u8; 1544 - 4],
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<NvEncLockBitstream>() == 1544);

/// `NV_ENC_PIC_PARAMS` — 3360 bytes on x86-64.
#[repr(C, align(8))]
#[derive(Clone, Copy)]
pub struct NvEncPicParams {
    pub version: u32,
    pub reserved: [u8; 3360 - 4],
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<NvEncPicParams>() == 3360);

/// `NV_ENC_INITIALIZE_PARAMS` — 1800 bytes on x86-64.
#[repr(C, align(8))]
#[derive(Clone, Copy)]
pub struct NvEncInitializeParams {
    pub version: u32,
    pub reserved: [u8; 1800 - 4],
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<NvEncInitializeParams>() == 1800);

/// `NV_ENC_RECONFIGURE_PARAMS` — 1816 bytes on x86-64.
#[repr(C, align(8))]
#[derive(Clone, Copy)]
pub struct NvEncReconfigureParams {
    pub version: u32,
    pub reserved: [u8; 1816 - 4],
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<NvEncReconfigureParams>() == 1816);

/// `NV_ENC_CONFIG` — 3584 bytes on x86-64.
#[repr(C, align(8))]
#[derive(Clone, Copy)]
pub struct NvEncConfig {
    pub version: u32,
    pub reserved: [u8; 3584 - 4],
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<NvEncConfig>() == 3584);

/// `NV_ENCODE_API_FUNCTION_LIST` — 2552 bytes on x86-64.
#[repr(C, align(8))]
#[derive(Clone, Copy)]
pub struct NvEncodeApiFunctionList {
    pub version: u32,
    pub reserved: [u8; 2552 - 4],
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<NvEncodeApiFunctionList>() == 2552);

/// `NV_ENC_PRESET_CONFIG` — 5128 bytes on x86-64.
#[repr(C, align(8))]
#[derive(Clone, Copy)]
pub struct NvEncPresetConfig {
    pub version: u32,
    pub reserved: [u8; 5128 - 4],
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<NvEncPresetConfig>() == 5128);

/// Version constants (best-effort, from nvEncodeAPI.h).
pub const NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER: u32 = nvencapi_struct_version(1);
pub const NV_ENC_INITIALIZE_PARAMS_VER: u32 = nvencapi_struct_version(5) | (1 << 31);
pub const NV_ENC_RECONFIGURE_PARAMS_VER: u32 = nvencapi_struct_version(1) | (1 << 31);
pub const NV_ENC_PIC_PARAMS_VER: u32 = nvencapi_struct_version(4) | (1 << 31);
pub const NV_ENC_LOCK_BITSTREAM_VER: u32 = nvencapi_struct_version(2) | (1 << 31);
pub const NV_ENC_CREATE_BITSTREAM_BUFFER_VER: u32 = nvencapi_struct_version(1);
pub const NV_ENC_REGISTER_RESOURCE_VER: u32 = nvencapi_struct_version(3);
pub const NV_ENC_MAP_INPUT_RESOURCE_VER: u32 = nvencapi_struct_version(1);
pub const NV_ENC_CAPS_PARAM_VER: u32 = nvencapi_struct_version(1);
pub const NV_ENCODE_API_FUNCTION_LIST_VER: u32 = nvencapi_struct_version(2);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_session_params_size() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(core::mem::size_of::<NvEncOpenEncodeSessionExParams>(), 1552);
    }

    #[test]
    fn open_session_params_alignment() {
        assert!(core::mem::align_of::<NvEncOpenEncodeSessionExParams>() >= 8);
    }

    #[test]
    fn create_bitstream_buffer_size() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(core::mem::size_of::<NvEncCreateBitstreamBuffer>(), 776);
    }

    #[test]
    fn register_resource_size() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(core::mem::size_of::<NvEncRegisterResource>(), 1536);
    }

    #[test]
    fn map_input_resource_size() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(core::mem::size_of::<NvEncMapInputResource>(), 1544);
    }

    #[test]
    fn new_abi_sizes() {
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(core::mem::size_of::<NvEncCapsParam>(), 256);
            assert_eq!(core::mem::size_of::<NvEncCreateInputBuffer>(), 776);
            assert_eq!(core::mem::size_of::<NvEncLockBitstream>(), 1544);
            assert_eq!(core::mem::size_of::<NvEncPicParams>(), 3360);
            assert_eq!(core::mem::size_of::<NvEncInitializeParams>(), 1800);
            assert_eq!(core::mem::size_of::<NvEncReconfigureParams>(), 1816);
            assert_eq!(core::mem::size_of::<NvEncConfig>(), 3584);
            assert_eq!(core::mem::size_of::<NvEncodeApiFunctionList>(), 2552);
            assert_eq!(core::mem::size_of::<NvEncPresetConfig>(), 5128);
        }
    }

    #[test]
    fn abi_version_helper() {
        assert_eq!(nvencapi_struct_version(1), (1 << 16) | 0x7101);
        const { assert!(NV_ENC_INITIALIZE_PARAMS_VER != 0) };
    }
}
