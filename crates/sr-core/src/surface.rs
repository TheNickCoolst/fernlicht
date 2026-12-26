//! GPU frame handles ([`NativeSurface`]) and the CPU fallback frame.
//!
//! # Ownership and threading rules of [`NativeSurface`]
//!
//! * A `NativeSurface` is an **owned, reference-counted handle** to one frame.
//!   The producer (capturer / decoder) creates it, hands it out, and forgets
//!   about it. The consumer (encoder / presenter) holds it until it is done.
//! * `clone()` is cheap: it increments the underlying refcount (IOSurface /
//!   DMA-BUF fd / COM texture is not copied). Producers should clone the handle
//!   they need to keep presenting and give the clone to the encoder, so the
//!   encoder never blocks the producer.
//! * `drop()` releases exactly one reference (CFRelease / close(fd) / Release).
//!   The last drop frees the GPU buffer.
//! * `NativeSurface` is `Send` (it can move to another thread) but **not
//!   `Sync`**: only one thread at a time owns a given handle. Share frames
//!   between threads by cloning the handle.
//! * The surface is **immutable** after creation. Do not write to the pixels
//!   of a surface you have handed out; allocate a new one instead.
//! * Platform variants only exist on their target OS. Code that is not
//!   platform specific should match on `NativeSurface::Cpu` and otherwise
//!   treat the surface as opaque.

use bytes::{Bytes, BytesMut};
use smallvec::SmallVec;

use crate::types::{PixelFormat, Resolution};

/// One plane of a CPU frame. `data` is a reference-counted byte buffer of
/// `height` rows with `stride` bytes per row (row padding bytes are included
/// in `stride` but may be anything).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Plane {
    /// Row-major pixel bytes.
    pub data: Bytes,
    /// Distance in bytes between the start of two consecutive rows.
    pub stride: usize,
}

impl Plane {
    /// Create a plane. `stride` must be at least the row byte width; the
    /// caller is responsible for `data.len() >= stride * height`.
    #[inline]
    pub fn new(data: Bytes, stride: usize) -> Self {
        Plane { data, stride }
    }

    /// Allocate a zeroed plane of `height` rows with `stride` bytes per row.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_core::Plane;
    /// let p = Plane::zeroed(4, 2);
    /// assert_eq!(p.data.len(), 8);
    /// assert_eq!(p.rows(), 2);
    /// ```
    #[inline]
    pub fn zeroed(stride: usize, height: usize) -> Self {
        // Guard against peer-driven huge allocations: cap total bytes and
        // never attempt an allocation above the limit.
        const MAX_PLANE_BYTES: usize = 256 * 1024 * 1024;
        let total = stride.saturating_mul(height);
        let bytes = if stride > MAX_PLANE_BYTES || total > MAX_PLANE_BYTES {
            0
        } else {
            total
        };
        Plane {
            data: BytesMut::zeroed(bytes).freeze(),
            stride,
        }
    }

    /// Number of rows that fit in `data`.
    #[inline]
    pub fn rows(&self) -> usize {
        self.data.len().checked_div(self.stride).unwrap_or(0)
    }
}

/// A CPU-accessible frame (the fallback path and the format used by fakes and
/// tests). Planes depend on the [`PixelFormat`]:
///
/// * `Bgra8`: 1 plane, `width * 4` bytes per row (or more with padding).
/// * `Nv12`: 2 planes, Y (`width` bytes/row) then interleaved UV
///   (`width` bytes/row, `height / 2` rows).
/// * `P010`: 2 planes, Y (`width * 2` bytes/row) then interleaved UV
///   (`width * 2` bytes/row, `height / 2` rows).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CpuFrame {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Pixel format (decides the plane layout).
    pub format: PixelFormat,
    /// Planes in format order. At most two planes are needed (Y + interleaved
    /// UV), so the inline capacity is 2 and avoids a heap allocation for every
    /// CPU frame.
    pub planes: SmallVec<[Plane; 2]>,
}

impl CpuFrame {
    /// Allocate a zeroed CPU frame in `format` with tightly packed rows.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_core::{CpuFrame, PixelFormat};
    /// let f = CpuFrame::zeroed(PixelFormat::Bgra8, 4, 4);
    /// assert_eq!(f.planes.len(), 1);
    /// assert_eq!(f.planes[0].stride, 16);
    /// ```
    #[inline]
    pub fn zeroed(format: PixelFormat, width: u32, height: u32) -> Self {
        // Guard against peer-driven huge allocations: an oversized frame
        // produces no planes instead of attempting a multi-gigabyte alloc.
        let max_dim = crate::CaptureConfig::MAX_DIMENSION;
        if width > max_dim || height > max_dim {
            return CpuFrame {
                width,
                height,
                format,
                planes: SmallVec::new(),
            };
        }
        let w = width as usize;
        let h = height as usize;
        let mut planes = SmallVec::new();
        match format {
            PixelFormat::Bgra8 => planes.push(Plane::zeroed(w.saturating_mul(4), h)),
            PixelFormat::Nv12 => {
                planes.push(Plane::zeroed(w, h));
                planes.push(Plane::zeroed(w, h.div_ceil(2)));
            }
            PixelFormat::P010 => {
                planes.push(Plane::zeroed(w.saturating_mul(2), h));
                planes.push(Plane::zeroed(w.saturating_mul(2), h.div_ceil(2)));
            }
        }
        CpuFrame {
            width,
            height,
            format,
            planes,
        }
    }

    /// Size of the frame.
    #[inline]
    pub fn size(&self) -> Resolution {
        Resolution::new(self.width, self.height)
    }
}

/// macOS: a retained `IOSurfaceRef`, marked as in use.
///
/// The mark is what keeps a decoder or a capture from drawing the next picture
/// into it: their pools ignore how often a surface is retained.
#[cfg(target_os = "macos")]
#[derive(Debug)]
pub struct IoSurface {
    ptr: *mut core::ffi::c_void,
    width: u32,
    height: u32,
    format: PixelFormat,
}

#[cfg(target_os = "macos")]
mod macos_ffi {
    use core::ffi::c_void;
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        pub fn CFRetain(cf: *const c_void) -> *const c_void;
        pub fn CFRelease(cf: *const c_void);
    }
    #[link(name = "IOSurface", kind = "framework")]
    extern "C" {
        fn IOSurfaceIncrementUseCount(surface: *mut c_void);
        fn IOSurfaceDecrementUseCount(surface: *mut c_void);
    }

    /// # Safety
    /// `surface` must be a valid `IOSurfaceRef`.
    pub unsafe fn hold(surface: *mut c_void) {
        // SAFETY: valid per the caller.
        unsafe {
            CFRetain(surface);
            IOSurfaceIncrementUseCount(surface);
        }
    }

    /// # Safety
    /// `surface` must have been passed to [`hold`], once per call.
    pub unsafe fn release(surface: *mut c_void) {
        // SAFETY: still alive because of `hold`.
        unsafe {
            IOSurfaceDecrementUseCount(surface);
            CFRelease(surface);
        }
    }
}

#[cfg(target_os = "macos")]
// SAFETY: IoSurface wraps a retained IOSurfaceRef pointer and integer metadata;
// it is moved between threads as a whole (never shared), so Send is sound.
unsafe impl Send for IoSurface {}

#[cfg(target_os = "macos")]
impl IoSurface {
    /// Wrap a raw `IOSurfaceRef`. **Retains** the surface and marks it as in use,
    /// so the caller keeps its own reference; passing a null pointer returns
    /// `None`.
    ///
    /// # Safety
    /// `ptr` must be null or a valid `IOSurfaceRef`.
    pub unsafe fn from_raw(
        ptr: *mut core::ffi::c_void,
        width: u32,
        height: u32,
        format: PixelFormat,
    ) -> Option<Self> {
        if ptr.is_null() {
            return None;
        }
        if width > crate::CaptureConfig::MAX_DIMENSION
            || height > crate::CaptureConfig::MAX_DIMENSION
        {
            return None;
        }
        // SAFETY: ptr is non-null and a valid IOSurfaceRef per caller contract.
        unsafe { macos_ffi::hold(ptr) };
        Some(IoSurface {
            ptr,
            width,
            height,
            format,
        })
    }

    /// Raw `IOSurfaceRef` (not retained; valid only while this value is alive).
    pub fn as_ptr(&self) -> *mut core::ffi::c_void {
        self.ptr
    }

    /// Frame width in pixels.
    #[inline]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Frame height in pixels.
    #[inline]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Pixel format of the surface.
    #[inline]
    pub fn format(&self) -> PixelFormat {
        self.format
    }
}

#[cfg(target_os = "macos")]
impl Clone for IoSurface {
    fn clone(&self) -> Self {
        // SAFETY: self.ptr is a valid retained IOSurfaceRef.
        unsafe { macos_ffi::hold(self.ptr) };
        IoSurface {
            ptr: self.ptr,
            width: self.width,
            height: self.height,
            format: self.format,
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for IoSurface {
    fn drop(&mut self) {
        // SAFETY: self.ptr is a valid retained IOSurfaceRef.
        unsafe { macos_ffi::release(self.ptr) };
    }
}

/// Windows: an `ID3D11Texture2D` plus its shared handle.
///
/// The wrapper owns one COM reference: `from_raw` takes ownership of the
/// reference passed by the caller, `Clone` calls `IUnknown::AddRef` and `Drop`
/// calls `IUnknown::Release`.
#[cfg(target_os = "windows")]
#[derive(Debug)]
pub struct D3d11Texture {
    texture: *mut core::ffi::c_void,
    shared_handle: isize,
    width: u32,
    height: u32,
    format: PixelFormat,
}

#[cfg(target_os = "windows")]
// SAFETY: D3d11Texture wraps a COM pointer plus metadata and is moved between
// threads as a whole (never shared); COM objects are apartment-agnostic here.
unsafe impl Send for D3d11Texture {}

#[cfg(target_os = "windows")]
impl D3d11Texture {
    /// Wrap an `ID3D11Texture2D*` and its shared handle (0 when not shared).
    /// Returns `None` when `texture` is null.
    ///
    /// Ownership: this takes ownership of **exactly one** COM reference. The
    /// caller must hand over a pointer obtained via `into_raw()` (which
    /// consumes one reference) or an equivalent single-reference transfer.
    /// Passing a borrowed pointer (for example `as_ptr()` without `AddRef`)
    /// leads to a double-free or a leak. `Drop` of the last clone calls
    /// `IUnknown::Release` through the vtable.
    pub fn from_raw(
        texture: *mut core::ffi::c_void,
        shared_handle: isize,
        width: u32,
        height: u32,
        format: PixelFormat,
    ) -> Option<Self> {
        if texture.is_null() {
            return None;
        }
        if width > crate::CaptureConfig::MAX_DIMENSION
            || height > crate::CaptureConfig::MAX_DIMENSION
        {
            return None;
        }
        Some(D3d11Texture {
            texture,
            shared_handle,
            width,
            height,
            format,
        })
    }

    /// Raw `ID3D11Texture2D*`.
    pub fn as_ptr(&self) -> *mut core::ffi::c_void {
        self.texture
    }

    /// Shared texture handle (for cross-device / cross-process sharing), or 0.
    pub fn shared_handle(&self) -> isize {
        self.shared_handle
    }

    /// Frame width in pixels.
    #[inline]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Frame height in pixels.
    #[inline]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Pixel format of the texture.
    pub fn format(&self) -> PixelFormat {
        self.format
    }
}

#[cfg(target_os = "windows")]
impl Clone for D3d11Texture {
    fn clone(&self) -> Self {
        // SAFETY: self.texture is a valid COM object with a vtable; slot 1 is AddRef.
        // IUnknown::AddRef is vtable slot 1.
        unsafe {
            type AddRefFn = unsafe extern "system" fn(*mut core::ffi::c_void) -> u32;
            let vtable = *(self.texture as *const *const usize);
            if !vtable.is_null() {
                let add_ref: AddRefFn = core::mem::transmute(*vtable.add(1));
                add_ref(self.texture);
            }
        }
        D3d11Texture {
            texture: self.texture,
            shared_handle: self.shared_handle,
            width: self.width,
            height: self.height,
            format: self.format,
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for D3d11Texture {
    fn drop(&mut self) {
        // SAFETY: self.texture is a valid COM object with a vtable; slot 2 is Release.
        // IUnknown::Release is vtable slot 2.
        unsafe {
            type ReleaseFn = unsafe extern "system" fn(*mut core::ffi::c_void) -> u32;
            let vtable = *(self.texture as *const *const usize);
            if !vtable.is_null() {
                let release: ReleaseFn = core::mem::transmute(*vtable.add(2));
                release(self.texture);
            }
        }
    }
}

/// Linux: a DMA-BUF frame. `fds`, `offsets` and `strides` have one entry per
/// plane. The wrapper owns the fds: `Clone` duplicates them with `dup(2)`,
/// dropping the last clone closes them with `close(2)`.
#[cfg(target_os = "linux")]
#[derive(Debug)]
pub struct DmaBufSurface {
    fds: SmallVec<[i32; 2]>,
    offsets: SmallVec<[u32; 2]>,
    strides: SmallVec<[u32; 2]>,
    modifier: u64,
    width: u32,
    height: u32,
    format: PixelFormat,
}

#[cfg(target_os = "linux")]
mod linux_ffi {
    extern "C" {
        pub fn close(fd: i32) -> i32;
        pub fn dup(fd: i32) -> i32;
    }
}

#[cfg(target_os = "linux")]
// SAFETY: DmaBufSurface wraps owned file descriptors and metadata and is moved
// between threads as a whole (never shared); fds are not aliased across threads.
unsafe impl Send for DmaBufSurface {}

#[cfg(target_os = "linux")]
impl DmaBufSurface {
    /// Wrap DMA-BUF plane descriptors. On success takes ownership of the
    /// `fds` (closes them on drop). On `None` the caller keeps ownership and
    /// must close them.
    ///
    /// Returns `None` when the plane vectors have different lengths or are
    /// empty, or when any fd is negative.
    pub fn from_raw(
        fds: &[i32],
        offsets: &[u32],
        strides: &[u32],
        modifier: u64,
        width: u32,
        height: u32,
        format: PixelFormat,
    ) -> Option<Self> {
        if fds.is_empty() || fds.len() != offsets.len() || fds.len() != strides.len() {
            return None;
        }
        // Cap plane count to avoid unbounded allocations from peer input.
        if fds.len() > 4 {
            return None;
        }
        if fds.iter().any(|&fd| fd < 0) {
            return None;
        }
        if width > crate::CaptureConfig::MAX_DIMENSION
            || height > crate::CaptureConfig::MAX_DIMENSION
        {
            return None;
        }
        Some(DmaBufSurface {
            fds: SmallVec::from_slice(fds),
            offsets: SmallVec::from_slice(offsets),
            strides: SmallVec::from_slice(strides),
            modifier,
            width,
            height,
            format,
        })
    }

    /// DMA-BUF file descriptors, one per plane.
    pub fn fds(&self) -> &[i32] {
        &self.fds
    }

    /// Byte offsets of the planes inside their fds.
    pub fn offsets(&self) -> &[u32] {
        &self.offsets
    }

    /// Row strides in bytes.
    pub fn strides(&self) -> &[u32] {
        &self.strides
    }

    /// DRM format modifier.
    pub fn modifier(&self) -> u64 {
        self.modifier
    }

    /// Frame width in pixels.
    #[inline]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Frame height in pixels.
    #[inline]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Pixel format of the surface.
    #[inline]
    pub fn format(&self) -> PixelFormat {
        self.format
    }
}

#[cfg(target_os = "linux")]
impl Clone for DmaBufSurface {
    fn clone(&self) -> Self {
        let mut fds = SmallVec::new();
        for &fd in &self.fds {
            // SAFETY: fd is a valid open file descriptor owned by self.
            let d = unsafe { linux_ffi::dup(fd) };
            // On failure store the original fd value: closing it twice would
            // be a bug, so store -1 instead and skip closing in Drop.
            fds.push(if d >= 0 { d } else { -1 });
        }
        DmaBufSurface {
            fds,
            offsets: self.offsets.clone(),
            strides: self.strides.clone(),
            modifier: self.modifier,
            width: self.width,
            height: self.height,
            format: self.format,
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for DmaBufSurface {
    fn drop(&mut self) {
        for &fd in &self.fds {
            if fd >= 0 {
                // SAFETY: fd >= 0 and owned by self; close once.
                unsafe { linux_ffi::close(fd) };
            }
        }
    }
}

/// Opaque, reference-counted GPU frame handle, or a CPU fallback frame.
///
/// See the [module docs](self) for ownership and threading rules.
#[derive(Debug, Clone)]
pub enum NativeSurface {
    /// CPU memory fallback (also used by fakes and tests).
    Cpu(CpuFrame),
    /// macOS: IOSurface-backed GPU frame (zero-copy VideoToolbox / Metal).
    #[cfg(target_os = "macos")]
    IoSurface(IoSurface),
    /// Windows: D3D11 texture (zero-copy Media Foundation / D3D11VA).
    #[cfg(target_os = "windows")]
    D3d11(D3d11Texture),
    /// Linux: DMA-BUF frame (zero-copy VA-API / EGL).
    #[cfg(target_os = "linux")]
    DmaBuf(DmaBufSurface),
}

impl NativeSurface {
    /// Wrap a raw `IOSurfaceRef` (retains it). See [`IoSurface::from_raw`].
    ///
    /// # Safety
    ///
    /// `ptr` must be null or a valid `IOSurfaceRef`. The wrapper retains the
    /// surface, so the caller keeps its own reference.
    #[cfg(target_os = "macos")]
    pub unsafe fn from_iosurface(
        ptr: *mut core::ffi::c_void,
        width: u32,
        height: u32,
        format: PixelFormat,
    ) -> Option<Self> {
        // SAFETY: caller guarantees ptr is null or valid IOSurfaceRef.
        unsafe { IoSurface::from_raw(ptr, width, height, format) }.map(NativeSurface::IoSurface)
    }

    /// Frame width in pixels.
    #[inline]
    pub fn width(&self) -> u32 {
        match self {
            NativeSurface::Cpu(f) => f.width,
            #[cfg(target_os = "macos")]
            NativeSurface::IoSurface(s) => s.width(),
            #[cfg(target_os = "windows")]
            NativeSurface::D3d11(t) => t.width(),
            #[cfg(target_os = "linux")]
            NativeSurface::DmaBuf(d) => d.width(),
        }
    }

    /// Frame height in pixels.
    #[inline]
    pub fn height(&self) -> u32 {
        match self {
            NativeSurface::Cpu(f) => f.height,
            #[cfg(target_os = "macos")]
            NativeSurface::IoSurface(s) => s.height(),
            #[cfg(target_os = "windows")]
            NativeSurface::D3d11(t) => t.height(),
            #[cfg(target_os = "linux")]
            NativeSurface::DmaBuf(d) => d.height(),
        }
    }

    /// Frame size in pixels.
    #[inline]
    pub fn size(&self) -> Resolution {
        Resolution::new(self.width(), self.height())
    }

    /// Pixel format of the surface.
    #[inline]
    pub fn format(&self) -> PixelFormat {
        match self {
            NativeSurface::Cpu(f) => f.format,
            #[cfg(target_os = "macos")]
            NativeSurface::IoSurface(s) => s.format(),
            #[cfg(target_os = "windows")]
            NativeSurface::D3d11(t) => t.format(),
            #[cfg(target_os = "linux")]
            NativeSurface::DmaBuf(d) => d.format(),
        }
    }

    /// Borrow the CPU frame when this is the `Cpu` variant.
    #[inline]
    pub fn as_cpu(&self) -> Option<&CpuFrame> {
        if let NativeSurface::Cpu(f) = self {
            Some(f)
        } else {
            None
        }
    }

    /// True when this is the `Cpu` variant.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_core::{CpuFrame, NativeSurface, PixelFormat};
    /// let s = NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 2, 2));
    /// assert!(s.is_cpu());
    /// ```
    #[inline]
    pub fn is_cpu(&self) -> bool {
        matches!(self, NativeSurface::Cpu(_))
    }
}

impl From<CpuFrame> for NativeSurface {
    fn from(f: CpuFrame) -> Self {
        NativeSurface::Cpu(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_frame_layouts() {
        let bgra = CpuFrame::zeroed(PixelFormat::Bgra8, 16, 8);
        assert_eq!(bgra.planes.len(), 1);
        assert_eq!(bgra.planes[0].stride, 64);
        assert_eq!(bgra.planes[0].rows(), 8);

        let nv12 = CpuFrame::zeroed(PixelFormat::Nv12, 16, 8);
        assert_eq!(nv12.planes.len(), 2);
        assert_eq!(nv12.planes[0].data.len(), 16 * 8);
        assert_eq!(nv12.planes[1].data.len(), 16 * 4);

        let p010 = CpuFrame::zeroed(PixelFormat::P010, 16, 8);
        assert_eq!(p010.planes[0].stride, 32);
        assert_eq!(p010.planes[1].data.len(), 32 * 4);
    }

    #[test]
    fn surface_clone_is_cheap_and_cpu_only() {
        let s = NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 4, 4));
        let c = s.clone();
        assert!(s.is_cpu());
        assert_eq!(s.size(), Resolution::new(4, 4));
        assert_eq!(c.size(), Resolution::new(4, 4));
        assert_eq!(s.format(), PixelFormat::Bgra8);
        // Bytes is ref-counted: cloning the plane does not copy the data.
        let f = s.as_cpu().unwrap();
        let p = f.planes[0].clone();
        assert_eq!(p.data.as_ptr(), f.planes[0].data.as_ptr());
    }

    #[test]
    fn plane_new_and_rows() {
        let data = bytes::Bytes::from(vec![0u8; 12]);
        let p = Plane::new(data.clone(), 4);
        assert_eq!(p.stride, 4);
        assert_eq!(p.rows(), 3);
        assert_eq!(p.data.as_ptr(), data.as_ptr());
    }

    #[test]
    fn native_surface_from_cpu_frame() {
        let f = CpuFrame::zeroed(PixelFormat::Nv12, 8, 4);
        let s = NativeSurface::from(f.clone());
        assert!(s.is_cpu());
        assert_eq!(s.width(), 8);
        assert_eq!(s.height(), 4);
        assert_eq!(s.format(), PixelFormat::Nv12);
        assert_eq!(s.size(), Resolution::new(8, 4));
        assert!(s.as_cpu().is_some());
    }

    #[test]
    fn native_surface_clone_cpu() {
        let s = NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 2, 2));
        let c = s.clone();
        assert_eq!(s.width(), c.width());
        assert_eq!(s.height(), c.height());
    }

    #[test]
    fn surface_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<NativeSurface>();
    }

    #[test]
    fn plane_zeroed_does_not_panic_on_overflow() {
        // Zero stride never allocates and rows() is 0 (no division by zero).
        let p = Plane::zeroed(0, usize::MAX);
        assert_eq!(p.data.len(), 0);
        assert_eq!(p.rows(), 0);
        // A normal small allocation works.
        let p = Plane::zeroed(4, 4);
        assert_eq!(p.data.len(), 16);
        assert_eq!(p.rows(), 4);
    }

    #[test]
    fn cpu_frame_zeroed_handles_zero_dimensions() {
        for fmt in [PixelFormat::Bgra8, PixelFormat::Nv12, PixelFormat::P010] {
            let f = CpuFrame::zeroed(fmt, 0, 0);
            assert_eq!(f.width, 0);
            assert_eq!(f.height, 0);
        }
    }

    #[test]
    fn adversarial_cpu_frame_oversized_does_not_allocate() {
        let f = CpuFrame::zeroed(PixelFormat::Bgra8, 100_000, 100_000);
        assert!(f.planes.is_empty());
        // plane zeroed with huge stride allocates nothing
        let p = Plane::zeroed(usize::MAX, 2);
        assert_eq!(p.data.len(), 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn adversarial_dmabuf_plane_count_cap() {
        let fds = [1, 2, 3, 4, 5];
        let offs = [0, 0, 0, 0, 0];
        let strs = [4, 4, 4, 4, 4];
        assert!(DmaBufSurface::from_raw(&fds, &offs, &strs, 0, 4, 4, PixelFormat::Bgra8).is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn adversarial_dmabuf_oversized_dimensions_rejected() {
        assert!(
            DmaBufSurface::from_raw(&[1], &[0], &[4], 0, 100_000, 4, PixelFormat::Bgra8).is_none()
        );
    }

    #[test]
    fn damaged_area_saturates() {
        // Huge rects must not overflow the sum.
        let mut cf = crate::CapturedFrame::new(
            0,
            crate::Resolution::new(1, 1),
            PixelFormat::Bgra8,
            NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 1, 1)),
        );
        cf.damage.push(crate::Rect::new(0, 0, u32::MAX, u32::MAX));
        cf.damage.push(crate::Rect::new(0, 0, u32::MAX, u32::MAX));
        assert_eq!(cf.damaged_area(), Some(u64::MAX));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn iosurface_from_raw_null_is_none() {
        assert!(unsafe {
            crate::NativeSurface::from_iosurface(std::ptr::null_mut(), 4, 4, PixelFormat::Bgra8)
        }
        .is_none());
        assert!(
            unsafe { IoSurface::from_raw(std::ptr::null_mut(), 4, 4, PixelFormat::Bgra8) }
                .is_none()
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dmabuf_from_raw_rejects_bad_input() {
        assert!(DmaBufSurface::from_raw(&[], &[1], &[1], 0, 4, 4, PixelFormat::Bgra8).is_none());
        assert!(DmaBufSurface::from_raw(&[-1], &[0], &[1], 0, 4, 4, PixelFormat::Bgra8).is_none());
        assert!(
            DmaBufSurface::from_raw(&[1, 2], &[0], &[1], 0, 4, 4, PixelFormat::Bgra8).is_none()
        );
    }

    #[test]
    fn native_surface_cpu_accessors() {
        let surf = NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 8, 4));
        assert!(surf.is_cpu());
        assert!(surf.as_cpu().is_some());
        assert_eq!(surf.width(), 8);
        assert_eq!(surf.height(), 4);
        assert_eq!(surf.format(), PixelFormat::Bgra8);
        assert_eq!(surf.as_cpu().unwrap().planes.len(), 1);
    }

    #[test]
    fn cpu_frame_zeroed_zero_and_oversized() {
        let f = CpuFrame::zeroed(PixelFormat::Bgra8, 0, 0);
        assert_eq!(f.planes.len(), 1);
        assert_eq!(f.planes[0].data.len(), 0);
        let f = CpuFrame::zeroed(PixelFormat::Bgra8, 100_000, 100_000);
        assert!(f.planes.is_empty()); // oversized -> no allocation
    }

    #[test]
    fn plane_zeroed_caps_allocation() {
        let p = Plane::zeroed(usize::MAX, 2);
        assert_eq!(p.data.len(), 0);
        assert_eq!(p.rows(), 0);
    }

    #[test]
    fn plane_rows_zero_stride() {
        let p = Plane {
            data: Bytes::new(),
            stride: 0,
        };
        // rows() must not panic on zero stride
        assert_eq!(p.rows(), 0);
        let q = Plane::zeroed(8, 4);
        assert_eq!(q.rows(), 4);
        assert_eq!(q.stride, 8);
    }
}

#[cfg(test)]
mod extra_tests {
    use super::*;

    #[test]
    fn plane_new_fields() {
        let data = bytes::Bytes::from(vec![1u8, 2, 3, 4]);
        let p = Plane::new(data.clone(), 4);
        assert_eq!(p.stride, 4);
        assert_eq!(p.data, data);
    }

    #[test]
    fn plane_default() {
        let p = Plane::default();
        assert_eq!(p.stride, 0);
        assert!(p.data.is_empty());
        assert_eq!(p.rows(), 0);
    }

    #[test]
    fn plane_rows_exact() {
        let p = Plane::zeroed(4, 3);
        assert_eq!(p.rows(), 3);
        assert_eq!(p.data.len(), 12);
    }

    #[test]
    fn plane_rows_partial() {
        // 10 bytes / stride 4 = 2 rows (remainder ignored)
        let p = Plane {
            data: bytes::Bytes::from(vec![0u8; 10]),
            stride: 4,
        };
        assert_eq!(p.rows(), 2);
    }

    #[test]
    fn plane_zeroed_cap_boundary() {
        const MAX: usize = 256 * 1024 * 1024;
        let p = Plane::zeroed(MAX, 1);
        assert_eq!(p.data.len(), MAX);
        let p = Plane::zeroed(MAX + 1, 1);
        assert_eq!(p.data.len(), 0);
    }

    #[test]
    fn plane_zeroed_huge_stride() {
        let p = Plane::zeroed(usize::MAX, 1);
        assert_eq!(p.data.len(), 0);
        assert_eq!(p.rows(), 0);
    }

    #[test]
    fn cpu_frame_size() {
        let f = CpuFrame::zeroed(PixelFormat::Bgra8, 8, 4);
        assert_eq!(f.size(), Resolution::new(8, 4));
    }

    #[test]
    fn cpu_frame_default() {
        let f = CpuFrame::default();
        assert_eq!(f.width, 0);
        assert_eq!(f.height, 0);
        assert_eq!(f.format, PixelFormat::Bgra8);
        assert!(f.planes.is_empty());
    }

    #[test]
    fn cpu_frame_zeroed_nv12_odd_height() {
        let f = CpuFrame::zeroed(PixelFormat::Nv12, 4, 3);
        assert_eq!(f.planes.len(), 2);
        // Y plane: 4*3
        assert_eq!(f.planes[0].data.len(), 4 * 3);
        // UV plane: 4 * ceil(3/2) = 4*2
        assert_eq!(f.planes[1].data.len(), 4 * 2);
    }

    #[test]
    fn cpu_frame_zeroed_p010() {
        let f = CpuFrame::zeroed(PixelFormat::P010, 4, 4);
        assert_eq!(f.planes.len(), 2);
        assert_eq!(f.planes[0].stride, 8);
        assert_eq!(f.planes[0].data.len(), 8 * 4);
        assert_eq!(f.planes[1].data.len(), 8 * 2);
    }

    #[test]
    fn cpu_frame_zeroed_bgra_stride() {
        let f = CpuFrame::zeroed(PixelFormat::Bgra8, 4, 4);
        assert_eq!(f.planes[0].stride, 16);
        assert_eq!(f.planes[0].data.len(), 16 * 4);
    }

    #[test]
    fn cpu_frame_zeroed_zero_dims() {
        for fmt in [PixelFormat::Bgra8, PixelFormat::Nv12, PixelFormat::P010] {
            let f = CpuFrame::zeroed(fmt, 0, 0);
            // first plane allocates 0 bytes (stride 0 * height 0)
            if !f.planes.is_empty() {
                assert_eq!(f.planes[0].data.len(), 0);
            }
        }
    }

    #[test]
    fn native_surface_cpu_accessors_all() {
        let surf = NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Nv12, 16, 8));
        assert!(surf.is_cpu());
        assert!(surf.as_cpu().is_some());
        assert_eq!(surf.width(), 16);
        assert_eq!(surf.height(), 8);
        assert_eq!(surf.format(), PixelFormat::Nv12);
        assert_eq!(surf.size(), Resolution::new(16, 8));
    }

    #[test]
    fn native_surface_from_cpu() {
        let f = CpuFrame::zeroed(PixelFormat::Bgra8, 2, 2);
        let s: NativeSurface = f.clone().into();
        assert!(s.is_cpu());
        assert_eq!(s.width(), 2);
    }

    #[test]
    fn native_surface_clone_cpu_equal() {
        let s = NativeSurface::Cpu(CpuFrame::zeroed(PixelFormat::Bgra8, 2, 2));
        let c = s.clone();
        assert_eq!(s.width(), c.width());
        assert_eq!(s.height(), c.height());
        assert_eq!(s.format(), c.format());
        assert_eq!(s.size(), c.size());
    }

    #[test]
    fn native_surface_is_send_check() {
        fn assert_send<T: Send>() {}
        assert_send::<NativeSurface>();
    }

    #[test]
    fn cpu_frame_clone_eq() {
        let f = CpuFrame::zeroed(PixelFormat::Bgra8, 4, 4);
        let c = f.clone();
        assert_eq!(f, c);
    }

    #[test]
    fn plane_clone_eq() {
        let p = Plane::zeroed(8, 4);
        let c = p.clone();
        assert_eq!(p, c);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn iosurface_from_raw_oversized_rejected() {
        assert!(unsafe {
            IoSurface::from_raw(
                std::ptr::null_mut::<core::ffi::c_void>().wrapping_add(1),
                100_000,
                4,
                PixelFormat::Bgra8,
            )
        }
        .is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn iosurface_from_raw_null() {
        assert!(
            unsafe { IoSurface::from_raw(std::ptr::null_mut(), 4, 4, PixelFormat::Bgra8) }
                .is_none()
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dmabuf_from_raw_valid() {
        // Use fd values that are non-negative; dup/close not called since we don't drop? Actually Drop closes.
        // Use -1? No, negative rejected. Use a real fd via /dev/null? Skip to avoid fd ownership issues.
        // Just test length mismatch and negative.
        let d = DmaBufSurface::from_raw(&[100, 101], &[0, 0], &[4, 4], 0, 4, 4, PixelFormat::Bgra8)
            .unwrap();
        std::mem::forget(d);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dmabuf_accessors() {
        let d =
            DmaBufSurface::from_raw(&[1, 2], &[0, 1], &[4, 8], 7, 4, 4, PixelFormat::Nv12).unwrap();
        assert_eq!(d.fds(), &[1, 2]);
        assert_eq!(d.offsets(), &[0, 1]);
        assert_eq!(d.strides(), &[4, 8]);
        assert_eq!(d.modifier(), 7);
        assert_eq!(d.width(), 4);
        assert_eq!(d.height(), 4);
        assert_eq!(d.format(), PixelFormat::Nv12);
        // clone and drop both - fds dup'd; close on drop is fine for these fake fds? close(-1)? no, 1/2 may be real-ish.
        // To avoid closing real fds, leak by forgetting.
        std::mem::forget(d);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn d3d11_from_raw_null() {
        assert!(
            D3d11Texture::from_raw(std::ptr::null_mut(), 0, 4, 4, PixelFormat::Bgra8).is_none()
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn d3d11_from_raw_oversized() {
        // non-null pointer but oversized dims -> None
        let p = 0x1000 as *mut core::ffi::c_void;
        assert!(D3d11Texture::from_raw(p, 0, 100_000, 4, PixelFormat::Bgra8).is_none());
    }
}
