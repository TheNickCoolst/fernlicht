//! VA display opened on a DRM render node (`/dev/dri/renderD*`).

use core::ffi::{c_char, c_int, CStr};
use std::fs::{File, OpenOptions};
use std::os::unix::io::AsRawFd;

use sr_core::{Error, Result};

use super::loader::VaApi;
use crate::ffi::*;

/// A VA display bound to one DRM render node. Not `Sync`; `Send` so the
/// encoder/decoder can be moved to its dedicated thread.
pub struct VaDisplay {
    api: VaApi,
    dpy: VADisplay,
    _fd: File,
    vendor: String,
}

// SAFETY: libva display handles are tied to the owning thread by contract;
// the sr-core traits are `Send` and the handle moves with the object. No
// other thread touches it while it is owned by the encoder/decoder.
// SAFETY: VaDisplay holds a raw dpy handle and a function table; both are
// Send (no thread-local state) and the display is not shared across threads.
unsafe impl Send for VaDisplay {}

impl VaDisplay {
    /// Open the first usable DRM render node and initialize libva.
    pub fn open() -> Result<Self> {
        let api = VaApi::load()?;
        let mut saw_permission = false;
        let mut last_err: Option<Error> = None;
        for idx in 128..=135 {
            let path = format!("/dev/dri/renderD{idx}");
            let fd = match OpenOptions::new().read(true).write(true).open(&path) {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                    saw_permission = true;
                    last_err = Some(Error::permission_denied(format!(
                        "cannot open {path}: {e} (add the user to the render/video group)"
                    )));
                    continue;
                }
                Err(e) => {
                    last_err = Some(Error::platform(format!("cannot open {path}: {e}")));
                    continue;
                }
            };
            // SAFETY: fd is a valid open DRM file descriptor.
            let dpy = unsafe { (api.va_get_display_drm)(fd.as_raw_fd()) };
            if dpy.is_null() {
                last_err = Some(Error::platform(format!(
                    "vaGetDisplayDRM({path}) returned NULL"
                )));
                continue;
            }
            let mut major: c_int = 0;
            let mut minor: c_int = 0;
            // SAFETY: dpy is a valid display handle.
            let status = unsafe { (api.va_initialize)(dpy, &mut major, &mut minor) };
            if status != VA_STATUS_SUCCESS {
                let msg = api.error_name(status);
                // SAFETY: dpy came from vaGetDisplayDRM; terminate the partial init.
                unsafe { (api.va_terminate)(dpy) };
                last_err = Some(Error::platform(format!(
                    "vaInitialize({path}) failed: {msg} (0x{:x})",
                    status as u32
                )));
                continue;
            }
            let vendor = match api.va_query_vendor_string {
                // SAFETY: called with a valid, initialized display.
                Some(f) => {
                    let p: *const c_char = unsafe { f(dpy) };
                    if p.is_null() {
                        String::new()
                    } else {
                        // SAFETY: libva returns a valid C string.
                        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
                    }
                }
                None => String::new(),
            };
            let _ = (major, minor, path);
            let _ = &vendor;
            return Ok(VaDisplay {
                api,
                dpy,
                _fd: fd,
                vendor,
            });
        }
        if let Some(e) = last_err {
            if saw_permission && matches!(e, Error::PermissionDenied(_)) {
                return Err(e);
            }
            return Err(Error::unsupported(format!("no usable VA-API device: {e}")));
        }
        Err(Error::unsupported(
            "no /dev/dri/renderD* device found (VA-API unavailable)",
        ))
    }

    /// The loaded function table.
    pub fn api(&self) -> &VaApi {
        &self.api
    }

    /// Raw display handle.
    pub fn raw(&self) -> VADisplay {
        self.dpy
    }

    /// Vendor string reported by the driver (may be empty).
    pub fn vendor(&self) -> &str {
        &self.vendor
    }

    /// Map a failing `VAStatus` to `sr_core::Error::Platform`.
    pub fn error(&self, status: VAStatus, what: &str) -> Error {
        Error::platform(format!(
            "VA-API {what} failed: {} (0x{:x})",
            self.api.error_name(status),
            status as u32
        ))
    }

    /// Check a `VAStatus`, returning `Err` with the driver message on failure.
    pub fn check(&self, status: VAStatus, what: &str) -> Result<()> {
        if status == VA_STATUS_SUCCESS {
            Ok(())
        } else {
            Err(self.error(status, what))
        }
    }

    /// Supported profiles.
    pub fn profiles(&self) -> Vec<c_int> {
        let mut buf = [0 as c_int; 64];
        let mut n = buf.len() as c_int;
        // SAFETY: buf has room for 64 entries; n is in/out.
        let st = unsafe { (self.api.va_query_config_profiles)(self.dpy, buf.as_mut_ptr(), &mut n) };
        if st != VA_STATUS_SUCCESS || n <= 0 {
            return Vec::new();
        }
        let n = (n as usize).min(buf.len());
        buf[..n].to_vec()
    }

    /// Entrypoints supported for `profile`.
    pub fn entrypoints(&self, profile: c_int) -> Vec<c_int> {
        let mut buf = [0 as c_int; 32];
        let mut n = buf.len() as c_int;
        // SAFETY: buf has room for 32 entries; n is in/out.
        let st = unsafe {
            (self.api.va_query_config_entrypoints)(self.dpy, profile, buf.as_mut_ptr(), &mut n)
        };
        if st != VA_STATUS_SUCCESS || n <= 0 {
            return Vec::new();
        }
        let n = (n as usize).min(buf.len());
        buf[..n].to_vec()
    }

    /// Query config attributes for a profile/entrypoint pair. `attribs` are
    /// updated in place; unsupported attributes are set to
    /// `VA_ATTRIB_NOT_SUPPORTED`.
    pub fn config_attributes(
        &self,
        profile: c_int,
        entrypoint: c_int,
        attribs: &mut [VAConfigAttrib],
    ) -> Result<()> {
        // SAFETY: attribs is a valid mutable slice.
        let st = unsafe {
            (self.api.va_get_config_attributes)(
                self.dpy,
                profile,
                entrypoint,
                attribs.as_mut_ptr(),
                attribs.len() as c_int,
            )
        };
        self.check(st, "vaGetConfigAttributes")
    }

    /// Pick the first entrypoint from `preferred` that the driver lists for
    /// `profile`.
    pub fn pick_entrypoint(&self, profile: c_int, preferred: &[c_int]) -> Option<c_int> {
        let eps = self.entrypoints(profile);
        preferred.iter().copied().find(|p| eps.contains(p))
    }

    /// Create surfaces with attributes.
    pub fn create_surfaces(
        &self,
        rt_format: u32,
        width: u32,
        height: u32,
        attribs: &mut [VASurfaceAttrib],
    ) -> Result<Vec<VASurfaceID>> {
        let mut ids = vec![VA_INVALID_SURFACE; 1];
        // SAFETY: ids has one slot; attribs is a valid mutable slice.
        let st = unsafe {
            (self.api.va_create_surfaces)(
                self.dpy,
                rt_format,
                width,
                height,
                ids.as_mut_ptr(),
                1,
                attribs.as_mut_ptr(),
                attribs.len() as u32,
            )
        };
        self.check(st, "vaCreateSurfaces")?;
        if ids[0] == VA_INVALID_SURFACE {
            return Err(Error::platform(
                "vaCreateSurfaces returned an invalid surface id",
            ));
        }
        Ok(ids)
    }

    /// Create `count` driver-allocated surfaces of `rt_format` with an
    /// optional usage hint.
    pub fn create_va_surfaces(
        &self,
        rt_format: u32,
        width: u32,
        height: u32,
        count: usize,
        usage_hint: Option<u32>,
    ) -> Result<Vec<VASurfaceID>> {
        let mut ids = vec![VA_INVALID_SURFACE; count];
        let mut attribs = Vec::new();
        if let Some(hint) = usage_hint {
            attribs.push(VASurfaceAttrib::int(
                VA_SURFACE_ATTRIB_USAGE_HINT,
                hint as i32,
            ));
        }
        let (ptr, n) = if attribs.is_empty() {
            (core::ptr::null_mut(), 0)
        } else {
            (attribs.as_mut_ptr(), attribs.len() as u32)
        };
        // SAFETY: ids has `count` slots, attribs is valid for n entries.
        let st = unsafe {
            (self.api.va_create_surfaces)(
                self.dpy,
                rt_format,
                width,
                height,
                ids.as_mut_ptr(),
                count as u32,
                ptr,
                n,
            )
        };
        self.check(st, "vaCreateSurfaces")?;
        if ids.contains(&VA_INVALID_SURFACE) {
            return Err(Error::platform(
                "vaCreateSurfaces returned an invalid surface id",
            ));
        }
        Ok(ids)
    }

    /// Import a DMA-BUF surface (from `sr_core::NativeSurface::DmaBuf`) into a
    /// VA surface using the DRM PRIME 2 path (`VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2`).
    ///
    /// Returns the new `VASurfaceID` on success. The caller owns it and must
    /// destroy it with [`VaDisplay::destroy_surfaces`] when done. Returns
    /// `Err` on any failure; the imported surface is not created.
    pub fn import_dmabuf(&self, dmabuf: &sr_core::DmaBufSurface) -> Result<VASurfaceID> {
        use crate::ffi::*;

        // Map sr-core pixel format -> DRM fourcc + VA rt format.
        let fourcc = crate::ffi::drm_fourcc_for_pixel_format(dmabuf.format());
        let rt_format = crate::ffi::va_rt_format_for_pixel_format(dmabuf.format());

        // Build the DRM PRIME 2 descriptor from the DMA-BUF plane metadata.
        let nobj = dmabuf.fds().len().min(4);
        let mut desc = VADRMPRIMESurfaceDescriptor {
            fourcc,
            width: dmabuf.width(),
            height: dmabuf.height(),
            num_objects: nobj as u32,
            ..Default::default()
        };
        for (object, &fd) in desc.objects.iter_mut().zip(dmabuf.fds()) {
            object.fd = fd;
            object.size = 0;
            object.drm_format_modifier = dmabuf.modifier();
        }
        desc.num_layers = 1;
        desc.layers[0].drm_format = fourcc;
        desc.layers[0].num_planes = dmabuf.fds().len() as u32;
        for i in 0..nobj.min(4) {
            desc.layers[0].object_index[i] = i as u32;
            desc.layers[0].offset[i] = dmabuf.offsets()[i];
            desc.layers[0].pitch[i] = dmabuf.strides()[i];
        }

        // Attribute carrying the descriptor pointer.
        // Memory type: DRM PRIME 2.
        let mem_type_attr = VASurfaceAttrib::int(
            VA_SURFACE_ATTRIB_MEMORY_TYPE,
            VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2 as i32,
        );
        // Descriptor attribute.
        let desc_attr = VASurfaceAttrib::ptr(
            VA_SURFACE_ATTRIB_EXTERNAL_BUFFER_DESCRIPTOR,
            &mut desc as *mut _ as *mut core::ffi::c_void,
        );
        // Build a two-element attribute list (memory type + descriptor).
        let mut attrib_list = [mem_type_attr, desc_attr];

        let mut ids = [VA_INVALID_SURFACE; 1];
        // SAFETY: desc and attrib_list live for the duration of the call; ids
        // has one slot.
        let st = unsafe {
            (self.api.va_create_surfaces)(
                self.dpy,
                rt_format,
                dmabuf.width(),
                dmabuf.height(),
                ids.as_mut_ptr(),
                1,
                attrib_list.as_mut_ptr(),
                attrib_list.len() as u32,
            )
        };
        self.check(st, "vaCreateSurfaces (DRM PRIME 2 import)")?;
        if ids[0] == VA_INVALID_SURFACE {
            return Err(Error::platform(
                "vaCreateSurfaces returned an invalid surface id",
            ));
        }
        Ok(ids[0])
    }

    /// Export a VA surface to a DMA-BUF (DRM PRIME 2) descriptor and wrap it
    /// in `sr_core::DmaBufSurface` for zero-copy present. The caller owns the
    /// returned surface (and its fds).
    pub fn export_dmabuf(&self, surface: VASurfaceID) -> Result<sr_core::DmaBufSurface> {
        use crate::ffi::*;
        mod e {
            extern "C" {
                pub fn dup(fd: i32) -> i32;
                pub fn close(fd: i32) -> i32;
            }
        }

        let mut desc = VADRMPRIMESurfaceDescriptor::default();
        // SAFETY: desc is a valid out-parameter for the duration of the call.
        let st = unsafe {
            (self.api.va_export_surface_handle)(
                self.dpy,
                surface,
                VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2,
                VA_EXPORT_SURFACE_READ_ONLY,
                &mut desc as *mut _ as *mut core::ffi::c_void,
            )
        };
        self.check(st, "vaExportSurfaceHandle")?;

        let nplanes = (desc.layers[0].num_planes as usize).min(4);
        if nplanes == 0 || desc.num_objects == 0 {
            return Err(Error::platform("vaExportSurfaceHandle returned no planes"));
        }
        let format = match crate::ffi::pixel_format_for_drm_fourcc(desc.fourcc) {
            Some(f) => f,
            None => {
                // Close exported fds before returning.
                for object in desc.objects.iter().take(desc.num_objects as usize) {
                    if object.fd >= 0 {
                        // SAFETY: fd is a valid exported DMA-BUF fd owned by us.
                        unsafe { e::close(object.fd) };
                    }
                }
                return Err(Error::unsupported(format!(
                    "unsupported exported DRM fourcc 0x{:x}",
                    desc.fourcc
                )));
            }
        };
        // Build per-plane fd list (dup so shared fds are independently owned).
        let mut fds: Vec<i32> = Vec::with_capacity(nplanes);
        let mut offsets: Vec<u32> = Vec::with_capacity(nplanes);
        let mut strides: Vec<u32> = Vec::with_capacity(nplanes);
        for i in 0..nplanes {
            let obj_idx = desc.layers[0].object_index[i] as usize;
            if obj_idx >= desc.num_objects as usize {
                // cleanup
                for &fd in &fds {
                    if fd >= 0 {
                        // SAFETY: fd is a valid owned DMA-BUF fd.
                        unsafe { e::close(fd) };
                    }
                }
                return Err(Error::platform(
                    "invalid object_index in exported descriptor",
                ));
            }
            let orig_fd = desc.objects[obj_idx].fd;
            // SAFETY: orig_fd is a valid exported DMA-BUF fd; dup is safe.
            let owned = unsafe { e::dup(orig_fd) };
            if owned < 0 {
                return Err(Error::platform("dup failed on exported DMA-BUF fd"));
            }
            fds.push(owned);
            offsets.push(desc.layers[0].offset[i]);
            strides.push(desc.layers[0].pitch[i]);
        }
        let modifier = desc.objects[0].drm_format_modifier;
        let width = desc.width;
        let height = desc.height;

        match sr_core::DmaBufSurface::from_raw(
            &fds, &offsets, &strides, modifier, width, height, format,
        ) {
            Some(s) => Ok(s),
            None => {
                for &fd in &fds {
                    if fd >= 0 {
                        // SAFETY: fd is a valid owned DMA-BUF fd.
                        unsafe { e::close(fd) };
                    }
                }
                Err(Error::platform("invalid exported DMA-BUF descriptor"))
            }
        }
    }

    /// Destroy surfaces (best effort).
    pub fn destroy_surfaces(&self, ids: &[VASurfaceID]) {
        if ids.is_empty() {
            return;
        }
        // SAFETY: ids is a valid slice; vaDestroySurfaces does not mutate the
        // array in practice, so passing the read-only pointer avoids a copy.
        let st = unsafe {
            (self.api.va_destroy_surfaces)(
                self.dpy,
                ids.as_ptr() as *mut VASurfaceID,
                ids.len() as c_int,
            )
        };
        if st != VA_STATUS_SUCCESS {
            let _ = (st, self.api.error_name(st));
        }
    }
}

impl Drop for VaDisplay {
    fn drop(&mut self) {
        // SAFETY: dpy was initialized by vaInitialize; terminate once.
        let st = unsafe { (self.api.va_terminate)(self.dpy) };
        if st != VA_STATUS_SUCCESS {
            let _ = (st, self.api.error_name(st));
        }
    }
}
