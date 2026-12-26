//! Safe wrapper around the ScreenCaptureKit shim (`sck_shim.m`).

use std::ffi::{c_char, c_void, CStr};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use sr_core::{
    CaptureConfig, CapturedFrame, Error, NativeSurface, PixelFormat, Resolution, Result,
};

type FrameCallback = extern "C" fn(*mut c_void, *mut c_void, u32, u32, u64);

extern "C" {
    fn sr_sck_start(
        display_id: u32,
        want_width: u32,
        want_height: u32,
        fps: u32,
        cb: FrameCallback,
        ctx: *mut c_void,
        err: *mut c_char,
        err_len: usize,
    ) -> *mut c_void;
    fn sr_sck_stop(handle: *mut c_void);
}

/// Newest undelivered frame; older ones are overwritten, never queued.
#[derive(Default)]
struct Latest {
    frame: Option<CapturedFrame>,
    closed: bool,
}

struct Shared {
    latest: Mutex<Latest>,
    ready: Condvar,
}

extern "C" fn on_frame(
    ctx: *mut c_void,
    surface: *mut c_void,
    width: u32,
    height: u32,
    pts_us: u64,
) {
    // SAFETY: ctx points at the `Shared` kept alive by `Session` until
    // `sr_sck_stop` has drained the callback queue.
    let shared = unsafe { &*(ctx as *const Shared) };
    let mut latest = shared.latest.lock().unwrap_or_else(|e| e.into_inner());
    if surface.is_null() {
        latest.closed = true;
    } else {
        let size = Resolution::new(width, height);
        // SAFETY: the shim passes a valid IOSurfaceRef; from_iosurface retains it.
        let surface = unsafe {
            NativeSurface::from_iosurface(surface, size.width, size.height, PixelFormat::Nv12)
        };
        if let Some(surface) = surface {
            latest.frame = Some(CapturedFrame::new(pts_us, size, PixelFormat::Nv12, surface));
        }
    }
    drop(latest);
    shared.ready.notify_one();
}

/// A running capture stream; dropping it stops the stream.
pub(crate) struct Session {
    handle: *mut c_void,
    shared: Arc<Shared>,
}

impl Session {
    /// Frames arrive at the display's native pixel size, not `config`'s. The one
    /// exception is `config` naming the native size cut to 16 rows (a crop).
    pub(crate) fn start(config: &CaptureConfig) -> Result<Self> {
        let shared = Arc::new(Shared {
            latest: Mutex::new(Latest::default()),
            ready: Condvar::new(),
        });
        let mut err = [0 as c_char; 256];
        // SAFETY: err is a writable buffer of the passed length; ctx stays
        // valid for the lifetime of the returned session.
        let handle = unsafe {
            sr_sck_start(
                config.display_id.unwrap_or(0),
                config.width,
                config.height,
                config.fps,
                on_frame,
                Arc::as_ptr(&shared) as *mut c_void,
                err.as_mut_ptr(),
                err.len(),
            )
        };
        if handle.is_null() {
            // SAFETY: the shim NUL-terminates the message with strlcpy.
            let message = unsafe { CStr::from_ptr(err.as_ptr()) };
            return Err(Error::platform(format!(
                "ScreenCaptureKit: {}",
                message.to_string_lossy()
            )));
        }
        Ok(Session { handle, shared })
    }

    /// Block until a changed frame arrives; `Ok(None)` while the screen is static.
    pub(crate) fn next_frame(&self, timeout: Duration) -> Result<Option<CapturedFrame>> {
        let deadline = Instant::now() + timeout;
        let mut latest = self.shared.latest.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(frame) = latest.frame.take() {
                return Ok(Some(frame));
            }
            if latest.closed {
                return Err(Error::platform("ScreenCaptureKit stream stopped"));
            }
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return Ok(None);
            };
            latest = self
                .shared
                .ready
                .wait_timeout(latest, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: handle came from sr_sck_start and is stopped exactly once.
        unsafe { sr_sck_stop(self.handle) };
    }
}
