//! Minimal PipeWire loader and runtime handle (Linux only).
//!
//! Loads `libpipewire-0.3.so` at runtime with `libloading` and reports whether
//! the library is available. A [`PipeWireRuntime`] owns the `pw_init`/`pw_deinit`
//! lifecycle. Full stream capture is still wired through the portal node id by
//! the Wayland backend; frame extraction is the remaining runtime work.

#[cfg(target_os = "linux")]
use libloading::{Library, Symbol};

#[cfg(target_os = "linux")]
use sr_core::DmaBufSurface;

#[cfg(target_os = "linux")]
use smallvec::SmallVec;
#[cfg(target_os = "linux")]
use std::sync::{Arc, Mutex};

/// Candidate shared-library names, in preference order.
#[cfg(target_os = "linux")]
pub const LIBRARY_NAMES: &[&str] = &["libpipewire-0.3.so.0", "libpipewire-0.3.so"];

#[cfg(target_os = "linux")]
type PwInitFn = unsafe extern "C" fn(*mut i32, *mut *mut *mut i8);

#[cfg(target_os = "linux")]
type PwDeinitFn = unsafe extern "C" fn();

#[cfg(target_os = "linux")]
type PwGetVersionFn = unsafe extern "C" fn() -> *const i8;

/// Runtime handle owning the PipeWire initialisation lifecycle.
#[cfg(target_os = "linux")]
pub struct PipeWireRuntime {
    _lib: Library,
    initialized: bool,
}

#[cfg(target_os = "linux")]
impl PipeWireRuntime {
    /// Load PipeWire and call `pw_init`.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// use sr_capture_linux::pipewire::PipeWireRuntime;
    /// let _ = PipeWireRuntime::new();
    /// ```
    pub fn new() -> sr_core::Result<Self> {
        let mut last_err: Option<String> = None;
        for name in LIBRARY_NAMES {
            // SAFETY: loading a shared library by name; failure is handled.
            match unsafe { Library::new(name) } {
                Ok(lib) => {
                    // SAFETY: symbol lookup; the library is kept alive by `self`.
                    let pw_init: Symbol<PwInitFn> = match unsafe { lib.get(b"pw_init\0") } {
                        Ok(s) => s,
                        Err(e) => {
                            last_err = Some(format!("pw_init symbol: {e}"));
                            continue;
                        }
                    };
                    // SAFETY: pw_init accepts null argc/argv.
                    unsafe { pw_init(std::ptr::null_mut(), std::ptr::null_mut()) };
                    return Ok(PipeWireRuntime {
                        _lib: lib,
                        initialized: true,
                    });
                }
                Err(e) => {
                    last_err = Some(format!("libpipewire load ({name}): {e}"));
                }
            }
        }
        Err(sr_core::Error::platform(
            last_err.unwrap_or_else(|| "libpipewire not available".to_string()),
        ))
    }

    /// Returns `true` when this handle successfully initialised PipeWire.
    pub fn initialized(&self) -> bool {
        self.initialized
    }

    /// Best-effort library version string.
    pub fn version(&self) -> Option<String> {
        // SAFETY: symbol lookup on a loaded library; null is handled.
        let sym: Result<Symbol<PwGetVersionFn>, _> =
            unsafe { self._lib.get(b"pw_get_library_version\0") };
        let sym = sym.ok()?;
        // SAFETY: call returns a (possibly null) C string.
        let ptr = unsafe { sym() };
        if ptr.is_null() {
            return None;
        }
        // SAFETY: ptr points to a NUL-terminated string owned by the library.
        Some(
            unsafe { std::ffi::CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned(),
        )
    }
}

#[cfg(target_os = "linux")]
impl Drop for PipeWireRuntime {
    fn drop(&mut self) {
        if self.initialized {
            // SAFETY: symbol lookup is optional; missing symbol is fine.
            if let Ok(sym) = unsafe { self._lib.get::<PwDeinitFn>(b"pw_deinit\0") } {
                // SAFETY: pw_deinit takes no arguments.
                unsafe { sym() };
            }
            self.initialized = false;
        }
    }
}

#[cfg(target_os = "linux")]
/// Returns `true` when `libpipewire-0.3.so` can be loaded.
///
/// # Examples
///
/// ```ignore
/// let _ = sr_capture_linux::pipewire::is_available();
/// ```
pub fn is_available() -> bool {
    for name in LIBRARY_NAMES {
        // SAFETY: loading a shared library by name; failure is handled.
        if unsafe { Library::new(name) }.is_ok() {
            return true;
        }
    }
    false
}

#[cfg(target_os = "linux")]
/// Attempt to initialise PipeWire (calls `pw_init`). Returns `Ok(())` when the
/// library loads and the symbol resolves. Does not create a stream.
///
/// # Examples
///
/// ```ignore
/// let _ = sr_capture_linux::pipewire::probe();
/// ```
pub fn probe() -> sr_core::Result<()> {
    let _rt = PipeWireRuntime::new()?;
    Ok(())
}

#[cfg(not(target_os = "linux"))]
/// Returns `false` on non-Linux targets.
pub fn is_available() -> bool {
    false
}

#[cfg(not(target_os = "linux"))]
pub fn probe() -> sr_core::Result<()> {
    Err(sr_core::Error::unsupported("pipewire is linux-only"))
}

/// Descriptor for a PipeWire DMA-BUF frame extracted from a `pw_buffer`.
///
/// This is a plain-data staging type so the extraction logic can be tested
/// without a live PipeWire stream.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PipeWireFrameDescriptor {
    /// DMA-BUF file descriptors, one per plane.
    pub fds: SmallVec<[i32; 4]>,
    /// Byte offsets of the planes inside their fds.
    pub offsets: SmallVec<[u32; 4]>,
    /// Row strides in bytes.
    pub strides: SmallVec<[u32; 4]>,
    /// DRM format modifier (0 for linear/unknown).
    pub modifier: u64,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
}

#[cfg(target_os = "linux")]
impl PipeWireFrameDescriptor {
    /// Validate plane vector lengths and dimensions.
    #[inline]
    pub fn validate(&self) -> bool {
        if self.fds.is_empty()
            || self.fds.len() != self.offsets.len()
            || self.fds.len() != self.strides.len()
            || self.fds.len() > 4
        {
            return false;
        }
        if self.fds.iter().any(|&fd| fd < 0) {
            return false;
        }
        if self.width == 0
            || self.height == 0
            || self.width > crate::MAX_DIM
            || self.height > crate::MAX_DIM
        {
            return false;
        }
        true
    }

    /// Convert into a `DmaBufSurface`, taking ownership of the fds.
    ///
    /// Returns `None` when validation fails. On `None` the caller keeps
    /// ownership of the descriptors (and must close the fds itself).
    pub fn into_surface(self, format: sr_core::PixelFormat) -> Option<DmaBufSurface> {
        if !self.validate() {
            return None;
        }
        DmaBufSurface::from_raw(
            &self.fds,
            &self.offsets,
            &self.strides,
            self.modifier,
            self.width,
            self.height,
            format,
        )
    }
}

/// Opaque PipeWire stream handle (Linux only).
///
/// Wraps the `pw_main_loop` / `pw_stream` lifecycle and converts queued
/// `pw_buffer`s into [`PipeWireFrameDescriptor`]s. Frame extraction happens in
/// the `process` callback; [`PipeWireStream::next_frame`] drives the main loop.
#[cfg(target_os = "linux")]
pub struct PipeWireStream {
    _runtime: PipeWireRuntime,
    main_loop: *mut std::ffi::c_void,
    stream: *mut std::ffi::c_void,
    state: *mut StreamState,
    node_id: u32,
    width: u32,
    height: u32,
    queue: Arc<Mutex<Vec<PipeWireFrameDescriptor>>>,
}

#[cfg(target_os = "linux")]
struct StreamState {
    stream: *mut std::ffi::c_void,
    frame_queue: Arc<Mutex<Vec<PipeWireFrameDescriptor>>>,
    width: u32,
    height: u32,
    dequeue: unsafe extern "C" fn(*mut std::ffi::c_void) -> *mut PwBuffer,
    queue_buffer: unsafe extern "C" fn(*mut std::ffi::c_void, *mut PwBuffer) -> i32,
}

#[cfg(target_os = "linux")]
#[repr(C)]
struct SpaChunk {
    offset: u32,
    size: u32,
    stride: i32,
    _user_data_size: u32,
}

#[cfg(target_os = "linux")]
#[repr(C)]
struct SpaData {
    type_: u32,
    flags: u32,
    fd: i32,
    data: *mut std::ffi::c_void,
    mapoffset: u32,
    maxsize: u32,
    _user_data: *mut std::ffi::c_void,
    chunk: *mut SpaChunk,
}

#[cfg(target_os = "linux")]
#[repr(C)]
struct SpaBuffer {
    n_datas: u32,
    datas: *mut SpaData,
    _n_meta: u32,
    _meta: *mut std::ffi::c_void,
    _user_data: *mut std::ffi::c_void,
}

#[cfg(target_os = "linux")]
#[repr(C)]
struct PwBuffer {
    _size: u64,
    _requested: u64,
    buffer: *mut SpaBuffer,
    _user_data: *mut std::ffi::c_void,
    _time: u64,
}

#[cfg(target_os = "linux")]
#[repr(C)]
struct PwStreamEvents {
    version: u32,
    destroy: Option<unsafe extern "C" fn(*mut std::ffi::c_void)>,
    state_changed: Option<unsafe extern "C" fn(*mut std::ffi::c_void, i32, i32, *const i8)>,
    control_info: Option<unsafe extern "C" fn(*mut std::ffi::c_void, u32, *const std::ffi::c_void)>,
    io_changed:
        Option<unsafe extern "C" fn(*mut std::ffi::c_void, u32, *mut std::ffi::c_void, u32)>,
    param_changed:
        Option<unsafe extern "C" fn(*mut std::ffi::c_void, u32, *const std::ffi::c_void)>,
    add_buffer: Option<unsafe extern "C" fn(*mut std::ffi::c_void, *mut PwBuffer)>,
    remove_buffer: Option<unsafe extern "C" fn(*mut std::ffi::c_void, *mut PwBuffer)>,
    process: Option<unsafe extern "C" fn(*mut std::ffi::c_void)>,
    drained: Option<unsafe extern "C" fn(*mut std::ffi::c_void)>,
    command: Option<unsafe extern "C" fn(*mut std::ffi::c_void, *const std::ffi::c_void)>,
    trigger_done: Option<unsafe extern "C" fn(*mut std::ffi::c_void)>,
}

#[cfg(target_os = "linux")]
const PW_DIRECTION_INPUT: i32 = 0;
#[cfg(target_os = "linux")]
const PW_STREAM_FLAG_AUTOCONNECT: u32 = 1;
#[cfg(target_os = "linux")]
#[cfg(target_os = "linux")]
const PW_STREAM_EVENTS_VERSION: u32 = 2;
#[cfg(target_os = "linux")]
impl PipeWireStream {
    /// Create a stream bound to `node_id`.
    pub fn new(node_id: u32, width: u32, height: u32) -> sr_core::Result<Self> {
        let runtime = PipeWireRuntime::new()?;
        // SAFETY: function pointer types match the installed PipeWire ABI.
        type PwMainLoopNew = unsafe extern "C" fn(*const std::ffi::c_void) -> *mut std::ffi::c_void;
        type PwMainLoopGetLoop =
            unsafe extern "C" fn(*mut std::ffi::c_void) -> *mut std::ffi::c_void;
        type PwPropertiesNew = unsafe extern "C" fn(*const i8, ...) -> *mut std::ffi::c_void;
        type PwStreamNewSimple = unsafe extern "C" fn(
            *mut std::ffi::c_void,
            *const i8,
            *mut std::ffi::c_void,
            *const PwStreamEvents,
            *mut std::ffi::c_void,
        ) -> *mut std::ffi::c_void;

        let lib = &runtime._lib;
        let pw_main_loop_new: libloading::Symbol<PwMainLoopNew> =
            unsafe { lib.get(b"pw_main_loop_new\0") }
                .map_err(|e| sr_core::Error::platform(format!("pw_main_loop_new: {e}")))?;
        let pw_main_loop_get_loop: libloading::Symbol<PwMainLoopGetLoop> =
            unsafe { lib.get(b"pw_main_loop_get_loop\0") }
                .map_err(|e| sr_core::Error::platform(format!("pw_main_loop_get_loop: {e}")))?;
        let pw_properties_new: libloading::Symbol<PwPropertiesNew> =
            unsafe { lib.get(b"pw_properties_new\0") }
                .map_err(|e| sr_core::Error::platform(format!("pw_properties_new: {e}")))?;

        // SAFETY: null loop pointer is accepted by PipeWire.
        let main_loop = unsafe { pw_main_loop_new(std::ptr::null()) };
        if main_loop.is_null() {
            return Err(sr_core::Error::platform("pw_main_loop_new failed"));
        }
        // SAFETY: main_loop is valid.
        let loop_ptr = unsafe { pw_main_loop_get_loop(main_loop) };

        let frame_queue = Arc::new(Mutex::new(Vec::new()));
        let dequeue: libloading::Symbol<
            unsafe extern "C" fn(*mut std::ffi::c_void) -> *mut PwBuffer,
        > = unsafe { lib.get(b"pw_stream_dequeue_buffer\0") }
            .map_err(|e| sr_core::Error::platform(format!("pw_stream_dequeue_buffer: {e}")))?;
        let queue_buffer: libloading::Symbol<
            unsafe extern "C" fn(*mut std::ffi::c_void, *mut PwBuffer) -> i32,
        > = unsafe { lib.get(b"pw_stream_queue_buffer\0") }
            .map_err(|e| sr_core::Error::platform(format!("pw_stream_queue_buffer: {e}")))?;
        // SAFETY: symbols are valid for the library lifetime.
        let dequeue_fn = *dequeue;
        let queue_buffer_fn = *queue_buffer;
        let state = Box::new(StreamState {
            stream: std::ptr::null_mut(),
            frame_queue: Arc::clone(&frame_queue),
            width,
            height,
            dequeue: dequeue_fn,
            queue_buffer: queue_buffer_fn,
        });
        let state_ptr = Box::into_raw(state);

        let props = unsafe {
            pw_properties_new(
                c"media.type".as_ptr(),
                c"Video".as_ptr(),
                c"media.category".as_ptr(),
                c"Capture".as_ptr(),
                std::ptr::null::<i8>(),
            )
        };

        let events = PwStreamEvents {
            version: PW_STREAM_EVENTS_VERSION,
            destroy: None,
            state_changed: None,
            control_info: None,
            io_changed: None,
            param_changed: None,
            add_buffer: None,
            remove_buffer: None,
            process: Some(on_process),
            drained: None,
            command: None,
            trigger_done: None,
        };

        let pw_stream_new_simple: libloading::Symbol<PwStreamNewSimple> =
            unsafe { lib.get(b"pw_stream_new_simple\0") }
                .map_err(|e| sr_core::Error::platform(format!("pw_stream_new_simple: {e}")))?;
        // SAFETY: loop and events are valid for the duration of this call.
        let stream = unsafe {
            pw_stream_new_simple(
                loop_ptr,
                c"superremote-capture".as_ptr(),
                props,
                &events,
                state_ptr as *mut std::ffi::c_void,
            )
        };
        if stream.is_null() {
            // SAFETY: reclaim the boxed state on failure.
            unsafe { drop(Box::from_raw(state_ptr)) };
            return Err(sr_core::Error::platform("pw_stream_new_simple failed"));
        }
        // SAFETY: state_ptr is valid and stream is now assigned.
        unsafe { (*state_ptr).stream = stream };

        Ok(PipeWireStream {
            _runtime: runtime,
            main_loop,
            stream,
            state: state_ptr,
            node_id,
            width,
            height,
            queue: frame_queue,
        })
    }

    /// Connect the stream to `node_id`.
    pub fn connect(&self) -> sr_core::Result<()> {
        type PwStreamConnect = unsafe extern "C" fn(
            *mut std::ffi::c_void,
            i32,
            u32,
            u32,
            *const *const std::ffi::c_void,
            u32,
        ) -> i32;
        // SAFETY: symbol lookup.
        let f: libloading::Symbol<PwStreamConnect> =
            unsafe { self._runtime._lib.get(b"pw_stream_connect\0") }
                .map_err(|e| sr_core::Error::platform(format!("pw_stream_connect: {e}")))?;
        // SAFETY: stream is valid.
        let rc = unsafe {
            f(
                self.stream,
                PW_DIRECTION_INPUT,
                self.node_id,
                PW_STREAM_FLAG_AUTOCONNECT,
                std::ptr::null(),
                0,
            )
        };
        if rc < 0 {
            return Err(sr_core::Error::platform(format!("pw_stream_connect: {rc}")));
        }
        Ok(())
    }

    /// Return the next queued frame, driving the main loop for up to `timeout`.
    pub fn next_frame(
        &mut self,
        timeout: std::time::Duration,
    ) -> sr_core::Result<Option<sr_core::CapturedFrame>> {
        // Drain any already queued descriptor first.
        let desc = {
            let mut q = self
                .queue
                .lock()
                .map_err(|_| sr_core::Error::platform("queue lock poisoned"))?;
            q.pop()
        };
        if let Some(d) = desc {
            return Ok(Some(descriptor_to_frame(d, self.width, self.height)?));
        }

        type PwMainLoopIterate = unsafe extern "C" fn(*mut std::ffi::c_void, i32) -> i32;
        // SAFETY: symbol lookup.
        let iterate: libloading::Symbol<PwMainLoopIterate> =
            unsafe { self._runtime._lib.get(b"pw_main_loop_iterate\0") }
                .map_err(|e| sr_core::Error::platform(format!("pw_main_loop_iterate: {e}")))?;
        let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        // SAFETY: main_loop is valid.
        let _ = unsafe { iterate(self.main_loop, ms) };

        let desc = {
            let mut q = self
                .queue
                .lock()
                .map_err(|_| sr_core::Error::platform("queue lock poisoned"))?;
            q.pop()
        };
        if let Some(d) = desc {
            Ok(Some(descriptor_to_frame(d, self.width, self.height)?))
        } else {
            Ok(None)
        }
    }

    /// Stop and release resources.
    pub fn stop(&mut self) {
        type PwStreamDisconnect = unsafe extern "C" fn(*mut std::ffi::c_void) -> i32;
        type PwStreamDestroy = unsafe extern "C" fn(*mut std::ffi::c_void);
        type PwMainLoopQuit = unsafe extern "C" fn(*mut std::ffi::c_void);
        // SAFETY: best-effort cleanup; ignore errors.
        if let Ok(f) = unsafe {
            self._runtime
                ._lib
                .get::<PwStreamDisconnect>(b"pw_stream_disconnect\0")
        } {
            unsafe { f(self.stream) };
        }
        if let Ok(f) = unsafe {
            self._runtime
                ._lib
                .get::<PwStreamDestroy>(b"pw_stream_destroy\0")
        } {
            unsafe { f(self.stream) };
        }
        if let Ok(f) = unsafe {
            self._runtime
                ._lib
                .get::<PwMainLoopQuit>(b"pw_main_loop_quit\0")
        } {
            unsafe { f(self.main_loop) };
        }
        if !self.state.is_null() {
            // SAFETY: reclaim boxed state.
            unsafe { drop(Box::from_raw(self.state)) };
            self.state = std::ptr::null_mut();
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for PipeWireStream {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(target_os = "linux")]
unsafe extern "C" fn on_process(user_data: *mut std::ffi::c_void) {
    if user_data.is_null() {
        return;
    }
    // SAFETY: user_data points to a StreamState allocated by PipeWireStream::new.
    let state = unsafe { &mut *(user_data as *mut StreamState) };
    let stream = state.stream;
    if stream.is_null() {
        return;
    }
    let buf = (state.dequeue)(stream);
    if buf.is_null() {
        return;
    }
    // SAFETY: buf points to a valid pw_buffer for the duration of this callback.
    let spa_buf = unsafe { (*buf).buffer };
    if !spa_buf.is_null() {
        // SAFETY: spa_buf points to a valid spa_buffer.
        let n = unsafe { (*spa_buf).n_datas };
        let datas = unsafe { (*spa_buf).datas };
        let mut fds = SmallVec::new();
        let mut offsets = SmallVec::new();
        let mut strides = SmallVec::new();
        for i in 0..n {
            // SAFETY: datas has at least n entries.
            let d = unsafe { &*datas.add(i as usize) };
            if d.fd >= 0 {
                let (off, stride) = if d.chunk.is_null() {
                    (0u32, 0u32)
                } else {
                    unsafe { ((*d.chunk).offset, (*d.chunk).stride as u32) }
                };
                fds.push(d.fd);
                offsets.push(off);
                strides.push(stride);
            }
        }
        if !fds.is_empty() {
            let desc = PipeWireFrameDescriptor {
                fds,
                offsets,
                strides,
                modifier: 0,
                width: state.width,
                height: state.height,
            };
            if desc.validate() {
                if let Ok(mut q) = state.frame_queue.lock() {
                    // Bound the queued-frame backlog to a few descriptors so a
                    // slow consumer cannot grow memory without limit.
                    if q.len() < 4 {
                        q.push(desc);
                    }
                }
            }
        }
    }
    // Return the buffer to PipeWire for reuse.
    let _ = (state.queue_buffer)(stream, buf);
}

#[cfg(target_os = "linux")]
fn descriptor_to_frame(
    desc: PipeWireFrameDescriptor,
    width: u32,
    height: u32,
) -> sr_core::Result<sr_core::CapturedFrame> {
    let width = if desc.width != 0 { desc.width } else { width };
    let height = if desc.height != 0 {
        desc.height
    } else {
        height
    };
    let surface = desc
        .into_surface(sr_core::PixelFormat::Bgra8)
        .map(sr_core::NativeSurface::DmaBuf)
        .ok_or_else(|| sr_core::Error::platform("bad dmabuf descriptor"))?;
    let mut damage = smallvec::SmallVec::new();
    damage.push(sr_core::Rect::new(0, 0, width, height));
    Ok(sr_core::CapturedFrame {
        pts_us: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_micros() as u64)
            .unwrap_or(0),
        size: sr_core::Resolution::new(width, height),
        format: sr_core::PixelFormat::Bgra8,
        damage,
        move_rects: smallvec::SmallVec::new(),
        surface,
        cursor: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn availability_does_not_panic() {
        let _ = is_available();
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires PipeWire runtime and portal node id"]
    fn stream_construction_smoke() {
        if !is_available() {
            return;
        }
        // Use node id 0; construction may still succeed even without a real node.
        let mut stream = match PipeWireStream::new(0, 640, 480) {
            Ok(s) => s,
            Err(_) => return,
        };
        let _ = stream.connect();
        let _ = stream.next_frame(std::time::Duration::from_millis(10));
        stream.stop();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn probe_returns_result() {
        let r = probe();
        if is_available() {
            let _ = r;
        } else {
            assert!(r.is_err());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn runtime_construction_matches_availability() {
        if is_available() {
            let rt = PipeWireRuntime::new().expect("runtime");
            assert!(rt.initialized());
            let _ = rt.version();
        } else {
            assert!(PipeWireRuntime::new().is_err());
        }
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn unavailable_off_linux() {
        assert!(!is_available());
        assert!(probe().is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn library_names_are_nonempty() {
        assert!(!LIBRARY_NAMES.is_empty());
        assert!(LIBRARY_NAMES.iter().all(|n| n.starts_with("libpipewire")));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn descriptor_validation() {
        use crate::MAX_DIM;
        let good = PipeWireFrameDescriptor {
            fds: smallvec::smallvec![1, 2],
            offsets: smallvec::smallvec![0, 0],
            strides: smallvec::smallvec![8, 8],
            modifier: 0,
            width: 4,
            height: 4,
        };
        assert!(good.validate());
        let bad_len = PipeWireFrameDescriptor {
            fds: smallvec::smallvec![1],
            offsets: smallvec::smallvec![0, 0],
            strides: smallvec::smallvec![8],
            modifier: 0,
            width: 4,
            height: 4,
        };
        assert!(!bad_len.validate());
        let bad_fd = PipeWireFrameDescriptor {
            fds: smallvec::smallvec![-1],
            offsets: smallvec::smallvec![0],
            strides: smallvec::smallvec![8],
            modifier: 0,
            width: 4,
            height: 4,
        };
        assert!(!bad_fd.validate());
        let bad_dim = PipeWireFrameDescriptor {
            fds: smallvec::smallvec![1],
            offsets: smallvec::smallvec![0],
            strides: smallvec::smallvec![8],
            modifier: 0,
            width: 0,
            height: 4,
        };
        assert!(!bad_dim.validate());
        let _ = MAX_DIM;
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn descriptor_into_surface_rejects_invalid() {
        let bad = PipeWireFrameDescriptor {
            fds: smallvec::smallvec![],
            offsets: smallvec::smallvec![],
            strides: smallvec::smallvec![],
            modifier: 0,
            width: 2,
            height: 2,
        };
        assert!(bad.into_surface(sr_core::PixelFormat::Bgra8).is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn descriptor_into_surface_accepts_valid_fd() {
        // SAFETY: open returns a valid fd or -1; we handle -1.
        let fd = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY) };
        if fd < 0 {
            return;
        }
        let desc = PipeWireFrameDescriptor {
            fds: smallvec::smallvec![fd],
            offsets: smallvec::smallvec![0],
            strides: smallvec::smallvec![8],
            modifier: 0,
            width: 2,
            height: 2,
        };
        let surf = desc.into_surface(sr_core::PixelFormat::Bgra8);
        assert!(surf.is_some());
        // Dropping the surface closes the fd.
        drop(surf);
    }
}
