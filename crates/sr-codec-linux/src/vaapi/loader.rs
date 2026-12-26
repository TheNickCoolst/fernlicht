//! Runtime loading of `libva.so.2` and `libva-drm.so.2` with `libloading`.
//! Every symbol is resolved once and stored as a typed function pointer.

use core::ffi::{c_char, c_int, c_void};
use std::ffi::CStr;

use libloading::Library;
use sr_core::{Error, Result};

use crate::ffi::*;

const VA_NAMES: &[&str] = &[
    "libva.so.2",
    "libva.so",
    "/usr/lib/x86_64-linux-gnu/libva.so.2",
    "/usr/lib/aarch64-linux-gnu/libva.so.2",
    "/usr/lib64/libva.so.2",
    "/usr/lib/libva.so.2",
];
const DRM_NAMES: &[&str] = &[
    "libva-drm.so.2",
    "libva-drm.so",
    "/usr/lib/x86_64-linux-gnu/libva-drm.so.2",
    "/usr/lib/aarch64-linux-gnu/libva-drm.so.2",
    "/usr/lib64/libva-drm.so.2",
    "/usr/lib/libva-drm.so.2",
];

fn open_library(names: &[&str]) -> Result<Library> {
    let mut last = String::new();
    for name in names {
        // SAFETY: loading a shared library runs its initializers; libva is a
        // standard system library and its initializers are safe.
        match unsafe { Library::new(name) } {
            Ok(lib) => return Ok(lib),
            Err(e) => last = format!("{name}: {e}"),
        }
    }
    Err(Error::unsupported(format!("cannot load libva ({last})")))
}

unsafe fn sym<T: Copy>(lib: &Library, name: &[u8]) -> Result<T> {
    // SAFETY: the caller supplies the correct function-pointer type for the
    // named symbol; the Library stays alive inside VaApi.
    match unsafe { lib.get::<T>(name) } {
        Ok(s) => Ok(*s),
        Err(e) => Err(Error::platform(format!(
            "libva symbol {} not found: {e}",
            String::from_utf8_lossy(&name[..name.len().saturating_sub(1)])
        ))),
    }
}

type FnGetDisplayDrm = unsafe extern "C" fn(c_int) -> VADisplay;
type FnInitialize = unsafe extern "C" fn(VADisplay, *mut c_int, *mut c_int) -> VAStatus;
type FnTerminate = unsafe extern "C" fn(VADisplay) -> VAStatus;
type FnErrorStr = unsafe extern "C" fn(VAStatus) -> *const c_char;
type FnVendorString = unsafe extern "C" fn(VADisplay) -> *const c_char;
type FnQueryProfiles = unsafe extern "C" fn(VADisplay, *mut c_int, *mut c_int) -> VAStatus;
type FnQueryEntrypoints =
    unsafe extern "C" fn(VADisplay, c_int, *mut c_int, *mut c_int) -> VAStatus;
type FnGetConfigAttributes =
    unsafe extern "C" fn(VADisplay, c_int, c_int, *mut VAConfigAttrib, c_int) -> VAStatus;
type FnCreateConfig = unsafe extern "C" fn(
    VADisplay,
    c_int,
    c_int,
    *mut VAConfigAttrib,
    c_int,
    *mut VAConfigID,
) -> VAStatus;
type FnDestroyConfig = unsafe extern "C" fn(VADisplay, VAConfigID) -> VAStatus;
type FnCreateContext = unsafe extern "C" fn(
    VADisplay,
    VAConfigID,
    c_int,
    c_int,
    c_int,
    *mut VASurfaceID,
    c_int,
    *mut VAContextID,
) -> VAStatus;
type FnDestroyContext = unsafe extern "C" fn(VADisplay, VAContextID) -> VAStatus;
type FnCreateSurfaces = unsafe extern "C" fn(
    VADisplay,
    u32,
    u32,
    u32,
    *mut VASurfaceID,
    u32,
    *mut VASurfaceAttrib,
    u32,
) -> VAStatus;
type FnDestroySurfaces = unsafe extern "C" fn(VADisplay, *mut VASurfaceID, c_int) -> VAStatus;
type FnCreateBuffer = unsafe extern "C" fn(
    VADisplay,
    VAContextID,
    c_int,
    u32,
    u32,
    *mut c_void,
    *mut VABufferID,
) -> VAStatus;
type FnDestroyBuffer = unsafe extern "C" fn(VADisplay, VABufferID) -> VAStatus;
type FnCreateImage =
    unsafe extern "C" fn(VADisplay, *mut VAImageFormat, c_int, c_int, *mut VAImage) -> VAStatus;
type FnDestroyImage = unsafe extern "C" fn(VADisplay, VAImageID) -> VAStatus;
type FnMapBuffer = unsafe extern "C" fn(VADisplay, VABufferID, *mut *mut c_void) -> VAStatus;
type FnUnmapBuffer = unsafe extern "C" fn(VADisplay, VABufferID) -> VAStatus;
type FnPutImage = unsafe extern "C" fn(
    VADisplay,
    VASurfaceID,
    VAImageID,
    c_int,
    c_int,
    u32,
    u32,
    c_int,
    c_int,
    u32,
    u32,
) -> VAStatus;
type FnGetImage =
    unsafe extern "C" fn(VADisplay, VASurfaceID, c_int, c_int, u32, u32, VAImageID) -> VAStatus;
type FnBeginPicture = unsafe extern "C" fn(VADisplay, VAContextID, VASurfaceID) -> VAStatus;
type FnRenderPicture =
    unsafe extern "C" fn(VADisplay, VAContextID, *mut VABufferID, c_int) -> VAStatus;
type FnEndPicture = unsafe extern "C" fn(VADisplay, VAContextID) -> VAStatus;
type FnSyncSurface = unsafe extern "C" fn(VADisplay, VASurfaceID) -> VAStatus;
type FnExportSurfaceHandle =
    unsafe extern "C" fn(VADisplay, VASurfaceID, u32, u32, *mut c_void) -> VAStatus;

/// Loaded libva function table.
pub struct VaApi {
    _va: Library,
    _va_drm: Library,
    pub va_get_display_drm: FnGetDisplayDrm,
    pub va_initialize: FnInitialize,
    pub va_terminate: FnTerminate,
    pub va_error_str: FnErrorStr,
    pub va_query_vendor_string: Option<FnVendorString>,
    pub va_query_config_profiles: FnQueryProfiles,
    pub va_query_config_entrypoints: FnQueryEntrypoints,
    pub va_get_config_attributes: FnGetConfigAttributes,
    pub va_create_config: FnCreateConfig,
    pub va_destroy_config: FnDestroyConfig,
    pub va_create_context: FnCreateContext,
    pub va_destroy_context: FnDestroyContext,
    pub va_create_surfaces: FnCreateSurfaces,
    pub va_destroy_surfaces: FnDestroySurfaces,
    pub va_create_buffer: FnCreateBuffer,
    pub va_destroy_buffer: FnDestroyBuffer,
    pub va_create_image: FnCreateImage,
    pub va_destroy_image: FnDestroyImage,
    pub va_map_buffer: FnMapBuffer,
    pub va_unmap_buffer: FnUnmapBuffer,
    pub va_put_image: FnPutImage,
    pub va_get_image: FnGetImage,
    pub va_begin_picture: FnBeginPicture,
    pub va_render_picture: FnRenderPicture,
    pub va_end_picture: FnEndPicture,
    pub va_sync_surface: FnSyncSurface,
    pub va_export_surface_handle: FnExportSurfaceHandle,
}

impl VaApi {
    /// Load both libraries and resolve all symbols used by the crate.
    pub fn load() -> Result<Self> {
        let va = open_library(VA_NAMES)?;
        let drm = open_library(DRM_NAMES)?;
        // SAFETY: symbols have the C signatures declared in libva.
        unsafe {
            Ok(VaApi {
                va_get_display_drm: sym::<FnGetDisplayDrm>(&drm, b"vaGetDisplayDRM\0")?,
                va_initialize: sym::<FnInitialize>(&va, b"vaInitialize\0")?,
                va_terminate: sym::<FnTerminate>(&va, b"vaTerminate\0")?,
                va_error_str: sym::<FnErrorStr>(&va, b"vaErrorStr\0")?,
                va_query_vendor_string: sym::<FnVendorString>(&va, b"vaQueryVendorString\0").ok(),
                va_query_config_profiles: sym::<FnQueryProfiles>(&va, b"vaQueryConfigProfiles\0")?,
                va_query_config_entrypoints: sym::<FnQueryEntrypoints>(
                    &va,
                    b"vaQueryConfigEntrypoints\0",
                )?,
                va_get_config_attributes: sym::<FnGetConfigAttributes>(
                    &va,
                    b"vaGetConfigAttributes\0",
                )?,
                va_create_config: sym::<FnCreateConfig>(&va, b"vaCreateConfig\0")?,
                va_destroy_config: sym::<FnDestroyConfig>(&va, b"vaDestroyConfig\0")?,
                va_create_context: sym::<FnCreateContext>(&va, b"vaCreateContext\0")?,
                va_destroy_context: sym::<FnDestroyContext>(&va, b"vaDestroyContext\0")?,
                va_create_surfaces: sym::<FnCreateSurfaces>(&va, b"vaCreateSurfaces\0")?,
                va_destroy_surfaces: sym::<FnDestroySurfaces>(&va, b"vaDestroySurfaces\0")?,
                va_create_buffer: sym::<FnCreateBuffer>(&va, b"vaCreateBuffer\0")?,
                va_destroy_buffer: sym::<FnDestroyBuffer>(&va, b"vaDestroyBuffer\0")?,
                va_create_image: sym::<FnCreateImage>(&va, b"vaCreateImage\0")?,
                va_destroy_image: sym::<FnDestroyImage>(&va, b"vaDestroyImage\0")?,
                va_map_buffer: sym::<FnMapBuffer>(&va, b"vaMapBuffer\0")?,
                va_unmap_buffer: sym::<FnUnmapBuffer>(&va, b"vaUnmapBuffer\0")?,
                va_put_image: sym::<FnPutImage>(&va, b"vaPutImage\0")?,
                va_get_image: sym::<FnGetImage>(&va, b"vaGetImage\0")?,
                va_begin_picture: sym::<FnBeginPicture>(&va, b"vaBeginPicture\0")?,
                va_render_picture: sym::<FnRenderPicture>(&va, b"vaRenderPicture\0")?,
                va_end_picture: sym::<FnEndPicture>(&va, b"vaEndPicture\0")?,
                va_sync_surface: sym::<FnSyncSurface>(&va, b"vaSyncSurface\0")?,
                va_export_surface_handle: sym::<FnExportSurfaceHandle>(
                    &va,
                    b"vaExportSurfaceHandle\0",
                )?,
                _va: va,
                _va_drm: drm,
            })
        }
    }

    /// Human-readable name for a `VAStatus`.
    pub fn error_name(&self, status: VAStatus) -> String {
        // SAFETY: vaErrorStr returns a static NUL-terminated string.
        let ptr = unsafe { (self.va_error_str)(status) };
        if ptr.is_null() {
            return format!("status 0x{:x}", status as u32);
        }
        // SAFETY: pointer checked above; libva returns a valid C string.
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }
}
