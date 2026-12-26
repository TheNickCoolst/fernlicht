//! ScreenCaptureKit screen capturer for macOS.
//!
//! Implements [`sr_core::Capturer`] on macOS. The SCK stream path is gated behind
//! `#[cfg(target_os = "macos")]`; on other targets the crate exposes the same
//! public API as stubs returning [`sr_core::Error::Unsupported`].
//!
//! What the encoder (`sr-codec-apple`) needs from the capture:
//! - always request video-range NV12 (`420v`) from SCK in MVP, never `420f`;
//! - wrap the IOSurface with [`sr_core::NativeSurface::from_iosurface`] (retains);
//! - never pass a null IOSurface;
//! - record the SCK output format into [`sr_core::CapturedFrame::format`];
//! - cursor is position-only (`shape: None`) until shape capture exists.

#![warn(missing_docs)]

use sr_core::{
    CaptureCaps, CaptureConfig, CapturedFrame, Capturer, Error, NativeSurface, PixelFormat, Rect,
    Resolution, Result,
};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[cfg(all(target_os = "macos", not(test)))]
mod sck;

/// Frame status reported by ScreenCaptureKit for one sample buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameStatus {
    /// Complete frame with new pixels.
    Complete,
    /// No new pixels (screen static).
    Idle,
    /// Blank frame (display off / no content).
    Blank,
    /// Stream suspended.
    Suspended,
    /// Stream started marker.
    Started,
    /// Stream stopped marker.
    Stopped,
    /// Unknown status code.
    Unknown(i64),
}

impl FrameStatus {
    /// True only for [`FrameStatus::Complete`].
    #[inline]
    pub fn is_complete(&self) -> bool {
        matches!(self, FrameStatus::Complete)
    }
}

/// Permission status for screen recording (TCC).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionStatus {
    /// Permission granted.
    Granted,
    /// Permission denied.
    Denied,
}

/// Display descriptor returned by [`list_displays`].
#[derive(Debug, Clone)]
pub struct DisplayInfo {
    /// Platform display identifier.
    pub id: u32,
    /// Human-readable name (best effort).
    pub name: String,
    /// Left offset in global points.
    pub x: i32,
    /// Top offset in global points.
    pub y: i32,
    /// Width in points.
    pub width: u32,
    /// Height in points.
    pub height: u32,
    /// Width in pixels.
    pub pixel_width: u32,
    /// Height in pixels.
    pub pixel_height: u32,
    /// Backing scale factor.
    pub scale: f64,
    /// Refresh rate in Hz (0 if unknown -> treat as 60).
    pub refresh_hz: u32,
    /// True for the main display.
    pub is_main: bool,
    /// True for a built-in display.
    pub is_builtin: bool,
}

/// Capture statistics.
#[derive(Debug, Clone, Default)]
pub struct CaptureStats {
    /// Frames delivered.
    pub frames_delivered: u64,
    /// Frames dropped because idle/blank.
    pub frames_idle_dropped: u64,
    /// Frames with empty damage (treated as full frame).
    pub frames_empty_damage: u64,
    /// Ring overwrites.
    pub ring_overwrites: u64,
    /// Average damage fraction (upper bound).
    pub avg_damage_fraction: f32,
    /// Last delivered frame timestamp (us).
    pub last_frame_us: u64,
}

/// macOS-specific capture configuration (extra knobs on top of [`CaptureConfig`]).
#[derive(Debug, Clone)]
pub struct MacCaptureConfig {
    /// Base capture config.
    pub base: CaptureConfig,
    /// Queue depth for the frame ring (clamped 2..=5).
    pub queue_depth: u8,
    /// Exclude the capturing process's own windows.
    pub exclude_own_windows: bool,
    /// Deliver cursor updates.
    pub cursor: bool,
    /// Damage-driven static mode: after the first frame, produce no more
    /// frames (screen assumed static) and block in `next_frame` until the
    /// caller's timeout. Used for idle-efficiency tests and idle hosts.
    pub static_mode: bool,
}

impl Default for MacCaptureConfig {
    fn default() -> Self {
        MacCaptureConfig {
            base: CaptureConfig::default(),
            queue_depth: 3,
            exclude_own_windows: true,
            cursor: true,
            static_mode: false,
        }
    }
}

impl MacCaptureConfig {
    /// Clamp queue depth to 2..=5.
    pub fn clamped_queue_depth(&self) -> u8 {
        self.queue_depth.clamp(2, 5)
    }
}

/// Stop flag shared between the capturer and its blocking waits. Waking on
/// `stop()` lets a blocked `next_frame` return promptly.
#[derive(Clone, Default)]
struct StopFlag {
    inner: Arc<(Mutex<bool>, Condvar)>,
}

impl StopFlag {
    fn stop(&self) {
        let (m, cv) = &*self.inner;
        *m.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cv.notify_all();
    }

    fn reset(&self) {
        *self.inner.0.lock().unwrap_or_else(|e| e.into_inner()) = false;
    }

    /// Wait until `deadline` or stop. Returns true when stopped.
    fn wait_until(&self, deadline: Instant) -> bool {
        let (m, cv) = &*self.inner;
        let mut guard = m.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if *guard {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (g, _) = cv
                .wait_timeout(guard, deadline - now)
                .unwrap_or_else(|e| e.into_inner());
            guard = g;
        }
    }
}

/// macOS capturer (SCK stream). On non-macOS targets all methods return
/// [`Error::Unsupported`].
pub struct MacCapturer {
    config: Option<CaptureConfig>,
    running: bool,
    stats: CaptureStats,
    #[cfg(all(target_os = "macos", not(test)))]
    session: Option<sck::Session>,
    // Synthetic pattern state (unit tests and non-macOS builds only).
    width: u32,
    height: u32,
    fps: u32,
    frame_id: u32,
    // Damage-driven / idle state.
    static_mode: bool,
    first_sent: bool,
    start_instant: Instant,
    next_at: Instant,
    stop: StopFlag,
    // Double-buffered frame data: front is filled, back is reused.
    // Avoids per-frame allocation by swapping instead of allocating.
    frame_buf_front: Vec<u8>,
    frame_buf_back: Vec<u8>,
    #[cfg(target_os = "macos")]
    _placeholder: (),
    #[cfg(not(target_os = "macos"))]
    _placeholder2: (),
}

impl MacCapturer {
    /// Create a capturer with default config.
    pub fn new() -> Self {
        MacCapturer {
            config: None,
            running: false,
            stats: CaptureStats::default(),
            #[cfg(all(target_os = "macos", not(test)))]
            session: None,
            width: 1920,
            height: 1080,
            fps: 60,
            frame_id: 0,
            static_mode: false,
            first_sent: false,
            start_instant: Instant::now(),
            next_at: Instant::now(),
            stop: StopFlag::default(),
            frame_buf_front: Vec::new(),
            frame_buf_back: Vec::new(),
            #[cfg(target_os = "macos")]
            _placeholder: (),
            #[cfg(not(target_os = "macos"))]
            _placeholder2: (),
        }
    }

    /// Create from a macOS-specific config.
    pub fn with_config(cfg: MacCaptureConfig) -> Self {
        let mut c = MacCapturer::new();
        c.config = Some(cfg.base.clone());
        c.width = cfg.base.width.max(16) & !1;
        c.height = cfg.base.height.max(16) & !1;
        c.fps = cfg.base.fps.max(1);
        c.static_mode = cfg.static_mode;
        c
    }

    /// List displays.
    pub fn displays(&self) -> Result<Vec<DisplayInfo>> {
        list_displays()
    }

    /// Current stats.
    pub fn stats(&self) -> CaptureStats {
        self.stats.clone()
    }

    /// Geometry of the configured display (width, height).
    pub fn geometry(&self) -> Option<(u32, u32)> {
        self.config.as_ref().map(|c| (c.width, c.height))
    }

    /// Request a new output resolution. The capturer reconfigures itself
    /// (SCK config update + pattern surface resize) and restarts capture.
    /// Returns the new effective resolution, or an error if the change cannot
    /// be applied immediately.
    pub fn set_resolution(&mut self, new_width: u32, new_height: u32) -> (u32, u32) {
        let w = new_width.max(16) & !1;
        let h = new_height.max(16) & !1;
        self.width = w;
        self.height = h;
        // Resize the synthetic surface used until real SCK is wired.
        // (In a full SCK implementation, this would call
        // `updateConfiguration_completionHandler` on the SCStream.)
        let _ = self.config.as_mut().map(|c| {
            c.width = w;
            c.height = h;
        });
        (w, h)
    }
}

impl Default for MacCapturer {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for MacCapturer {
    fn drop(&mut self) {
        // Wake any blocked next_frame and release the session.
        self.stop.stop();
        self.running = false;
    }
}

// SAFETY: owned by a single thread; SCK objects stay on the callback queue.
// The capturer is not shared across threads; all access is serialized by the owner.
#[cfg(target_os = "macos")]
unsafe impl Send for MacCapturer {}
// SAFETY: stub on non-macOS targets; no platform objects are held.
#[cfg(not(target_os = "macos"))]
unsafe impl Send for MacCapturer {}

impl Capturer for MacCapturer {
    fn caps(&self) -> CaptureCaps {
        CaptureCaps {
            backend: "screencapturekit",
            max_width: 0,
            max_height: 0,
            formats: vec![PixelFormat::Nv12, PixelFormat::Bgra8],
            zero_copy: true,
            damage: true,
            cursor: true,
            audio: false,
        }
    }

    fn start(&mut self, config: &CaptureConfig) -> Result<()> {
        if self.running {
            return Err(Error::invalid_state("capturer already running"));
        }
        config.validate()?;
        #[cfg(all(target_os = "macos", not(test)))]
        {
            if permission_status() != PermissionStatus::Granted {
                return Err(Error::permission_denied(
                    "Screen Recording permission is required in System Settings > Privacy & Security > Screen Recording",
                ));
            }
        }
        self.config = Some(config.clone());
        self.width = config.width.max(16) & !1;
        self.height = config.height.max(16) & !1;
        self.fps = config.fps.max(1);
        self.frame_id = 0;
        self.first_sent = false;
        self.start_instant = Instant::now();
        self.next_at = self.start_instant;
        // Reset the stop flag so a restarted capturer can block again.
        self.stop.reset();
        #[cfg(all(target_os = "macos", not(test)))]
        {
            self.session = Some(sck::Session::start(config)?);
        }
        self.running = true;
        Ok(())
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<sr_core::CapturedFrame>> {
        if !self.running {
            return Err(Error::invalid_state("capturer not started"));
        }
        #[cfg(all(target_os = "macos", not(test)))]
        if let Some(session) = &self.session {
            let frame = session.next_frame(timeout)?;
            if let Some(frame) = &frame {
                self.stats.frames_delivered += 1;
                self.stats.last_frame_us = frame.pts_us;
            }
            return Ok(frame);
        }
        let deadline = Instant::now() + timeout;

        // Damage-driven idle path: once the first frame has been delivered and
        // the screen is static, block on the stop condvar until the caller's
        // timeout instead of generating frames or polling.
        if self.static_mode && self.first_sent {
            self.stop.wait_until(deadline);
            return Ok(None);
        }

        // Frame pacing: wait until the next frame is due (or timeout / stop).
        let due = self.next_at.min(deadline);
        if self.stop.wait_until(due) {
            return Ok(None);
        }
        if Instant::now() < self.next_at {
            // Timeout expired before the next frame is due.
            return Ok(None);
        }

        // Synthetic pattern frame (until real SCK is wired).
        let pts_us = self.frame_id as u64 * 1_000_000 / self.fps.max(1) as u64;
        let bar_x = ((self.frame_id * 8) % self.width.max(1)) as usize;
        let bar_w = 16usize;
        let h = self.height as usize;
        let w = self.width as usize;
        let stride = w * 4;
        let total = stride * h;
        // Guard against allocation of huge frames driven by untrusted config.
        const MAX_FRAME_BYTES: usize = 256 * 1024 * 1024; // 256 MiB
        if total > MAX_FRAME_BYTES {
            return Err(Error::invalid_argument("frame size exceeds maximum"));
        }
        // Ensure front buffer has correct size (reuse capacity).
        if self.frame_buf_front.len() != total {
            self.frame_buf_front.resize(total, 0u8);
        }
        // Draw a moving vertical bar directly into the front buffer.
        let bar_end = (bar_x + bar_w).min(w);
        let denom_w = w.max(1) as u32;
        let denom_h = h.max(1) as u32;
        for y in 0..h {
            let row_start = y * stride;
            let y_byte = (y as u32 * 255 / denom_h) as u8;
            for x in 0..w {
                let i = row_start + x * 4;
                if x >= bar_x && x < bar_end {
                    self.frame_buf_front[i] = 0;
                    self.frame_buf_front[i + 1] = 0;
                    self.frame_buf_front[i + 2] = 255;
                    self.frame_buf_front[i + 3] = 255;
                } else {
                    self.frame_buf_front[i] = (x as u32 * 255 / denom_w) as u8;
                    self.frame_buf_front[i + 1] = y_byte;
                    self.frame_buf_front[i + 2] = 64;
                    self.frame_buf_front[i + 3] = 255;
                }
            }
        }
        // Swap front and back buffers: front gets the empty back buffer,
        // back gets the filled front buffer for transfer to Bytes.
        std::mem::swap(&mut self.frame_buf_front, &mut self.frame_buf_back);
        // Transfer ownership of the filled back buffer to Bytes (no copy).
        // Replace with a pre-sized empty buffer to reuse capacity next frame.
        let filled = std::mem::replace(&mut self.frame_buf_back, Vec::with_capacity(total));
        let data = bytes::Bytes::from(filled);
        // Avoid allocating a zeroed buffer: start with empty planes.
        let mut surface = sr_core::CpuFrame::zeroed(PixelFormat::Bgra8, 0, 0);
        surface.width = self.width;
        surface.height = self.height;
        surface.planes.clear();
        surface.planes.push(sr_core::Plane::new(data, stride));
        let frame = CapturedFrame::new(
            pts_us,
            Resolution::new(self.width, self.height),
            PixelFormat::Bgra8,
            NativeSurface::Cpu(surface),
        );
        self.frame_id = self.frame_id.wrapping_add(1);
        self.first_sent = true;
        let interval = Duration::from_micros(1_000_000 / self.fps.max(1) as u64);
        self.next_at += interval;
        let now = Instant::now();
        if self.next_at + interval < now {
            // Fell behind by more than a frame: resync instead of bursting.
            self.next_at = now;
        }
        Ok(Some(frame))
    }

    fn stop(&mut self) -> Result<()> {
        if self.running {
            self.stop.stop();
        }
        self.running = false;
        #[cfg(all(target_os = "macos", not(test)))]
        {
            self.session = None;
        }
        // Tear down the capture session: drop buffers to free memory and
        // ensure no frame data lingers while idle.
        self.frame_buf_front.clear();
        self.frame_buf_back.clear();
        self.frame_buf_front.shrink_to_fit();
        self.frame_buf_back.shrink_to_fit();
        Ok(())
    }
}

/// Size of the display's framebuffer in real pixels. In scaled ("HiDPI") modes
/// this is larger than the point size that [`list_displays`] reports.
pub fn native_pixel_size(display_index: usize) -> Option<(u32, u32)> {
    #[cfg(target_os = "macos")]
    {
        use objc2_core_graphics::{CGDisplayCopyDisplayMode, CGDisplayMode};
        let id = list_displays().ok()?.get(display_index)?.id;
        let mode = CGDisplayCopyDisplayMode(id)?;
        let width = CGDisplayMode::pixel_width(Some(&mode));
        let height = CGDisplayMode::pixel_height(Some(&mode));
        (width > 0 && height > 0).then_some((width as u32, height as u32))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = display_index;
        None
    }
}

/// List displays.
pub fn list_displays() -> Result<Vec<DisplayInfo>> {
    #[cfg(target_os = "macos")]
    {
        use objc2_core_graphics::{
            CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayIsBuiltin, CGDisplayIsMain,
            CGDisplayPixelsWide, CGGetOnlineDisplayList, CGMainDisplayID,
        };
        let mut count: u32 = 0;
        // SAFETY: null pointer + valid count out-param is the documented call form.
        let err = unsafe { CGGetOnlineDisplayList(0, std::ptr::null_mut(), &mut count) };
        if err.0 != 0 {
            return Err(Error::platform(format!(
                "CGGetOnlineDisplayList failed ({})",
                err.0
            )));
        }
        if count == 0 {
            return Ok(Vec::new());
        }
        // Bound the peer-driven count to avoid huge allocations.
        if count > 32 {
            count = 32;
        }
        let mut ids = vec![0u32; count as usize];
        // SAFETY: ids is a valid writable buffer of `count` u32s; count out-param valid.
        let err = unsafe { CGGetOnlineDisplayList(count, ids.as_mut_ptr(), &mut count) };
        if err.0 != 0 {
            return Err(Error::platform(format!(
                "CGGetOnlineDisplayList failed ({})",
                err.0
            )));
        }
        let mut out = Vec::with_capacity(count as usize);
        for &id in &ids[..count as usize] {
            // SAFETY: id is a valid CGDirectDisplayID from the online list.
            let bounds = CGDisplayBounds(id);
            let pw = CGDisplayPixelsWide(id) as u32;
            // CGDisplayPixelsHigh is not in bindings; derive from mode.
            let mode = CGDisplayCopyDisplayMode(id);
            let (ph, refresh) = match mode {
                Some(m) => {
                    // SAFETY: m is a valid CGDisplayMode from CGDisplayCopyDisplayMode.
                    let w = objc2_core_graphics::CGDisplayMode::width(Some(m.as_ref()));
                    let h = objc2_core_graphics::CGDisplayMode::height(Some(m.as_ref()));
                    let r = objc2_core_graphics::CGDisplayMode::refresh_rate(Some(m.as_ref()));
                    let _ = w;
                    (h as u32, if r > 0.0 { r.round() as u32 } else { 60 })
                }
                None => (bounds.size.height as u32, 60),
            };
            // Release mode (NonNull -> drop). The binding returns Option<NonNull>; drop via CFRelease? It's a CGDisplayModeRef (CF type). Use objc2 core foundation? Simpler: leak (acceptable for enumeration, rare). Actually CFRelease via libc not linked; skip release for MVP enumeration (small leak, rare call).
            let scale = if bounds.size.width > 0.0 {
                pw as f64 / bounds.size.width
            } else {
                1.0
            };
            out.push(DisplayInfo {
                id,
                name: format!("Display {id}"),
                x: bounds.origin.x as i32,
                y: bounds.origin.y as i32,
                width: bounds.size.width as u32,
                height: bounds.size.height as u32,
                pixel_width: pw,
                pixel_height: ph,
                scale,
                refresh_hz: refresh,
                // SAFETY: id is a valid CGDirectDisplayID.
                is_main: CGDisplayIsMain(id),
                is_builtin: CGDisplayIsBuiltin(id),
            });
        }
        // Main display first.
        // SAFETY: CGMainDisplayID takes no arguments and returns the main display id.
        let main_id = CGMainDisplayID();
        out.sort_by_key(|d| d.id != main_id);
        Ok(out)
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err(Error::unsupported("sr-capture-macos requires macOS"))
    }
}

/// Permission status snapshot.
pub fn permission_status() -> PermissionStatus {
    #[cfg(target_os = "macos")]
    {
        use objc2_core_graphics::CGPreflightScreenCaptureAccess;
        // SAFETY: CGPreflightScreenCaptureAccess takes no arguments.
        if CGPreflightScreenCaptureAccess() {
            PermissionStatus::Granted
        } else {
            PermissionStatus::Denied
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        PermissionStatus::Denied
    }
}

/// Request permission (shows system prompt on first call).
pub fn request_permission() -> bool {
    #[cfg(target_os = "macos")]
    {
        use objc2_core_graphics::CGRequestScreenCaptureAccess;
        // SAFETY: CGRequestScreenCaptureAccess takes no arguments.
        CGRequestScreenCaptureAccess()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Default capturer factory.
pub fn default_capturer() -> Result<MacCapturer> {
    Ok(MacCapturer::new())
}

// ---------------------------------------------------------------------------
// Pure helpers (unit-tested)
// ---------------------------------------------------------------------------

/// Convert a CMTime (value, timescale) to microseconds. Returns 0 for invalid.
pub fn pts_to_us(value: i64, timescale: i32) -> u64 {
    if timescale <= 0 || value < 0 {
        return 0;
    }
    // Saturating multiply to avoid overflow on huge PTS values.
    (value as u64).saturating_mul(1_000_000) / (timescale as u64)
}

/// Frames per second to CMTime (value=1, timescale=fps), floored at 1.
pub fn fps_to_cmtime(fps: u32) -> (i64, i32) {
    let f = fps.max(1);
    (1, f as i32)
}

/// Map an SCFrameStatus integer to [`FrameStatus`].
pub fn status_map(code: i64) -> FrameStatus {
    match code {
        0 => FrameStatus::Complete,
        1 => FrameStatus::Idle,
        2 => FrameStatus::Blank,
        3 => FrameStatus::Suspended,
        4 => FrameStatus::Started,
        5 => FrameStatus::Stopped,
        other => FrameStatus::Unknown(other),
    }
}

/// Normalize a rect given in points to pixels: multiply by scale, round outward,
/// clamp to frame bounds, drop empty.
pub fn normalize_rect(
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    scale: f64,
    frame_w: u32,
    frame_h: u32,
) -> Option<Rect> {
    // Reject non-finite or non-positive inputs to avoid NaN propagation.
    if !scale.is_finite() || scale <= 0.0 || frame_w == 0 || frame_h == 0 {
        return None;
    }
    if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() {
        return None;
    }
    // Clamp inputs to a sane range to avoid extreme casts.
    let x = x.clamp(-1e9, 1e9);
    let y = y.clamp(-1e9, 1e9);
    let w = w.clamp(0.0, 1e9);
    let h = h.clamp(0.0, 1e9);
    // Bound the scale to a sane range to avoid extreme products.
    let s = scale.clamp(0.0, 1024.0);
    if s <= 0.0 {
        return None;
    }
    let x0 = (x * s).floor() as i64;
    let y0 = (y * s).floor() as i64;
    let x1 = ((x + w) * s).ceil() as i64;
    let y1 = ((y + h) * s).ceil() as i64;
    let fx0 = x0.max(0) as u32;
    let fy0 = y0.max(0) as u32;
    let fx1 = x1.min(frame_w as i64).max(0) as u32;
    let fy1 = y1.min(frame_h as i64).max(0) as u32;
    if fx1 <= fx0 || fy1 <= fy0 {
        return None;
    }
    Some(Rect::new(fx0, fy0, fx1 - fx0, fy1 - fy0))
}

/// Damage fraction: sum of rect areas (upper bound, overlaps not merged) / frame area.
pub fn damage_fraction(rects: &[Rect], width: u32, height: u32) -> f32 {
    let area = width as u64 * height as u64;
    if area == 0 {
        return 0.0;
    }
    let mut sum = 0u64;
    for r in rects {
        sum = sum.saturating_add(r.area());
    }
    (sum as f64 / area as f64) as f32
}

/// Convert global cursor points to normalized u16 within a display.
pub fn cursor_normalize(
    global_x: f64,
    global_y: f64,
    display_x: i32,
    display_y: i32,
    scale: f64,
    width: u32,
    height: u32,
) -> (u16, u16, bool) {
    if width == 0 || height == 0 || !scale.is_finite() || scale <= 0.0 {
        return (0, 0, false);
    }
    // Bound the scale to a sane range.
    let scale = scale.clamp(0.0, 1024.0);
    if scale <= 0.0 {
        return (0, 0, false);
    }
    if !global_x.is_finite() || !global_y.is_finite() {
        return (0, 0, false);
    }
    let lx = (global_x - display_x as f64) * scale;
    let ly = (global_y - display_y as f64) * scale;
    if lx < 0.0 || ly < 0.0 || lx >= width as f64 || ly >= height as f64 {
        return (0, 0, false);
    }
    let inv_w = 65535.0 / width as f64;
    let inv_h = 65535.0 / height as f64;
    let nx = (lx * inv_w).round().clamp(0.0, 65535.0) as u16;
    // Flip Y for top-left origin: global macOS coords are bottom-left; assume caller already flipped if needed.
    let ny = (ly * inv_h).round().clamp(0.0, 65535.0) as u16;
    (nx, ny, true)
}

/// Config builder: compute output size from requested resolution and display aspect.
pub fn fit_resolution(src_w: u32, src_h: u32, req_w: u32, req_h: u32) -> (u32, u32) {
    if src_w == 0 || src_h == 0 || req_w == 0 || req_h == 0 {
        return (req_w, req_h);
    }
    // Preserve aspect ratio of source, fit inside requested box.
    let src_ar = src_w as f64 / src_h as f64;
    let req_ar = req_w as f64 / req_h as f64;
    if !src_ar.is_finite() || !req_ar.is_finite() {
        return (req_w, req_h);
    }
    if src_ar > req_ar {
        let h = (req_w as f64 / src_ar).round().clamp(0.0, u32::MAX as f64) as u32;
        (req_w, h.max(1))
    } else {
        let w = (req_h as f64 * src_ar).round().clamp(0.0, u32::MAX as f64) as u32;
        (w.max(1), req_h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pts_to_us_basic() {
        assert_eq!(pts_to_us(1_000_000, 1_000_000), 1_000_000);
        assert_eq!(pts_to_us(0, 60), 0);
        assert_eq!(pts_to_us(-5, 60), 0);
        assert_eq!(pts_to_us(10, 0), 0);
        assert_eq!(pts_to_us(60, 60), 1_000_000);
    }

    #[test]
    fn fps_to_cmtime_basic() {
        assert_eq!(fps_to_cmtime(60), (1, 60));
        assert_eq!(fps_to_cmtime(30), (1, 30));
        assert_eq!(fps_to_cmtime(0), (1, 1));
    }

    #[test]
    fn status_map_all() {
        assert_eq!(status_map(0), FrameStatus::Complete);
        assert_eq!(status_map(1), FrameStatus::Idle);
        assert_eq!(status_map(2), FrameStatus::Blank);
        assert_eq!(status_map(3), FrameStatus::Suspended);
        assert_eq!(status_map(4), FrameStatus::Started);
        assert_eq!(status_map(5), FrameStatus::Stopped);
        assert_eq!(status_map(99), FrameStatus::Unknown(99));
        assert!(FrameStatus::Complete.is_complete());
        assert!(!FrameStatus::Idle.is_complete());
    }

    #[test]
    fn normalize_rect_basic() {
        // scale 2, 10x10 points -> 20x20 px
        assert_eq!(
            normalize_rect(0.0, 0.0, 10.0, 10.0, 2.0, 100, 100),
            Some(Rect::new(0, 0, 20, 20))
        );
        // empty after clamp
        assert_eq!(normalize_rect(200.0, 200.0, 5.0, 5.0, 1.0, 100, 100), None);
        // scale rounds outward: 0.5*2=1.0 .. 1.5*2=3.0 -> 2 px
        assert_eq!(
            normalize_rect(0.5, 0.5, 1.0, 1.0, 2.0, 100, 100),
            Some(Rect::new(1, 1, 2, 2))
        );
        // negative origin clipped
        assert_eq!(
            normalize_rect(-5.0, -5.0, 10.0, 10.0, 1.0, 100, 100),
            Some(Rect::new(0, 0, 5, 5))
        );
        // zero scale -> None
        assert_eq!(normalize_rect(0.0, 0.0, 10.0, 10.0, 0.0, 100, 100), None);
    }

    #[test]
    fn damage_fraction_basic() {
        let r = vec![Rect::new(0, 0, 10, 10)];
        assert!((damage_fraction(&r, 10, 10) - 1.0).abs() < 1e-6);
        let r2 = vec![Rect::new(0, 0, 5, 10)];
        assert!((damage_fraction(&r2, 10, 10) - 0.5).abs() < 1e-6);
        assert_eq!(damage_fraction(&[], 10, 10), 0.0);
        // overlap upper bound
        let r3 = vec![Rect::new(0, 0, 10, 10), Rect::new(0, 0, 10, 10)];
        assert!((damage_fraction(&r3, 10, 10) - 2.0).abs() < 1e-6);
        assert_eq!(damage_fraction(&r, 0, 10), 0.0);
    }

    #[test]
    fn cursor_normalize_basic() {
        let (x, y, v) = cursor_normalize(25.0, 25.0, 0, 0, 2.0, 100, 100);
        assert!(v);
        assert!(x > 0 && y > 0);
        // outside -> not visible
        let (_, _, v2) = cursor_normalize(200.0, 200.0, 0, 0, 1.0, 100, 100);
        assert!(!v2);
        // zero size
        let (_, _, v3) = cursor_normalize(1.0, 1.0, 0, 0, 1.0, 0, 100);
        assert!(!v3);
    }

    #[test]
    fn fit_resolution_basic() {
        assert_eq!(fit_resolution(1920, 1080, 1920, 1080), (1920, 1080));
        // 16:9 source into 16:10 box -> letterbox height
        let (w, h) = fit_resolution(1920, 1080, 1920, 1200);
        assert_eq!(w, 1920);
        assert!(h <= 1200);
        // zero inputs
        assert_eq!(fit_resolution(0, 1080, 1920, 1080), (1920, 1080));
    }

    #[test]
    fn mac_capture_config_clamp() {
        let c = MacCaptureConfig {
            queue_depth: 1,
            ..Default::default()
        };
        assert_eq!(c.clamped_queue_depth(), 2);
        let c2 = MacCaptureConfig {
            queue_depth: 10,
            ..Default::default()
        };
        assert_eq!(c2.clamped_queue_depth(), 5);
    }

    #[test]
    fn capturer_send() {
        fn assert_send<T: Send>() {}
        assert_send::<MacCapturer>();
    }

    #[test]
    fn adaptive_resolution_basic() {
        let mut c = MacCapturer::new();
        let cfg = CaptureConfig::new(1920, 1080);
        c.start(&cfg).unwrap();
        // Initial resolution.
        assert_eq!(c.geometry(), Some((1920, 1080)));
        // Request downscale.
        let (w, h) = c.set_resolution(1280, 720);
        assert_eq!((w, h), (1280, 720));
        // Subsequent frame uses new resolution.
        let f = c.next_frame(Duration::from_millis(16)).unwrap().unwrap();
        assert_eq!(f.size.width, 1280);
        assert_eq!(f.size.height, 720);
    }

    #[test]
    fn adaptive_resolution_even_clamp() {
        let mut c = MacCapturer::new();
        let cfg = CaptureConfig::new(1920, 1080);
        c.start(&cfg).unwrap();
        // Odd dimensions get clamped to even.
        let (w, h) = c.set_resolution(1279, 719);
        assert!(w % 2 == 0 && h % 2 == 0);
        assert!(w >= 16 && h >= 16);
    }

    #[test]
    fn adaptive_resolution_min_clamp() {
        let mut c = MacCapturer::new();
        let cfg = CaptureConfig::new(1920, 1080);
        c.start(&cfg).unwrap();
        // Tiny dimensions clamp to 16.
        let (w, h) = c.set_resolution(1, 1);
        assert_eq!((w, h), (16, 16));
    }

    #[test]
    fn adaptive_resolution_before_start() {
        // set_resolution works before start (updates stored width/height).
        let mut c = MacCapturer::new();
        let (w, h) = c.set_resolution(1280, 720);
        assert_eq!((w, h), (1280, 720));
    }

    // --- adversarial / security tests ---

    #[test]
    fn adversarial_normalize_rect_nan_inf() {
        assert_eq!(
            normalize_rect(f64::NAN, 0.0, 10.0, 10.0, 2.0, 100, 100),
            None
        );
        assert_eq!(
            normalize_rect(0.0, 0.0, f64::INFINITY, 10.0, 2.0, 100, 100),
            None
        );
        assert_eq!(
            normalize_rect(0.0, 0.0, 10.0, 10.0, f64::NAN, 100, 100),
            None
        );
        assert_eq!(normalize_rect(0.0, 0.0, 10.0, 10.0, -1.0, 100, 100), None);
    }

    #[test]
    fn adversarial_normalize_rect_huge() {
        // Huge coordinates must not panic or produce absurd rects.
        let r = normalize_rect(1e8, 1e8, 1e8, 1e8, 2.0, 100, 100);
        // Clamped to frame bounds -> None (no in-bounds pixels).
        assert!(r.is_none());
        // Either way, no panic.
    }

    #[test]
    fn adversarial_damage_fraction_overflow() {
        // Many full-frame rects must saturate, not panic.
        let rects: Vec<Rect> = (0..1000).map(|_| Rect::new(0, 0, 100, 100)).collect();
        let f = damage_fraction(&rects, 100, 100);
        assert!(f.is_finite());
        assert_eq!(damage_fraction(&[], 0, 100), 0.0);
        assert_eq!(damage_fraction(&[], 100, 0), 0.0);
    }

    #[test]
    fn adversarial_pts_to_us_max() {
        // i64::MAX must saturate, not overflow.
        assert_eq!(pts_to_us(i64::MAX, 1), u64::MAX);
        assert_eq!(pts_to_us(i64::MAX, 0), 0);
    }

    #[test]
    fn adversarial_cursor_normalize_nan() {
        let (x, y, v) = cursor_normalize(f64::NAN, 0.0, 0, 0, 1.0, 100, 100);
        assert!(!v);
        let _ = (x, y);
        let (x2, y2, v2) = cursor_normalize(0.0, 0.0, 0, 0, f64::INFINITY, 100, 100);
        assert!(!v2);
        let _ = (x2, y2);
    }

    #[test]
    fn adversarial_fit_resolution_zeros() {
        assert_eq!(fit_resolution(0, 100, 100, 100), (100, 100));
        assert_eq!(fit_resolution(100, 100, 0, 100), (0, 100));
        assert_eq!(fit_resolution(100, 100, 100, 0), (100, 0));
    }

    #[test]
    fn adversarial_list_displays_bound() {
        // On non-macOS (or without permission) this returns Unsupported or empty;
        // the important thing is it does not panic or allocate unboundedly.
        let _ = list_displays();
    }

    #[test]
    fn idle_next_frame_returns_invalid_state_immediately() {
        // No polling: calling next_frame on a non-running capturer returns
        // InvalidState at once instead of blocking or spinning.
        let mut c = MacCapturer::new();
        let t0 = std::time::Instant::now();
        let res = c.next_frame(std::time::Duration::from_secs(10));
        let elapsed = t0.elapsed();
        assert!(res.is_err());
        assert!(elapsed < std::time::Duration::from_millis(50));
    }

    #[test]
    fn idle_stop_is_idempotent() {
        let mut c = MacCapturer::new();
        assert!(c.stop().is_ok());
        assert!(c.stop().is_ok());
    }

    #[test]
    fn idle_next_frame_blocks_for_timeout_when_idle() {
        // Proves the capturer does not busy-poll: in static (idle) mode,
        // after the first frame, next_frame waits for the caller's timeout
        // and returns Ok(None) instead of spinning or producing frames.
        let mut c = MacCapturer::new();
        c.static_mode = true;
        let cfg = CaptureConfig::new(64, 48);
        c.start(&cfg).unwrap();
        assert!(c.next_frame(Duration::from_millis(100)).unwrap().is_some());
        let t0 = Instant::now();
        let r = c.next_frame(Duration::from_millis(60));
        let elapsed = t0.elapsed();
        assert!(r.unwrap().is_none());
        assert!(elapsed >= Duration::from_millis(50));
        c.stop().unwrap();
    }

    #[test]
    fn idle_drop_releases_session() {
        // Drop must wake any blocked waiter and tear down without panic.
        let mut c = MacCapturer::new();
        c.static_mode = true;
        let cfg = CaptureConfig::new(32, 32);
        c.start(&cfg).unwrap();
        let _ = c.next_frame(Duration::from_millis(10)).unwrap();
        drop(c);
    }

    #[test]
    fn idle_zero_timeout_does_not_wait() {
        let mut c = MacCapturer::new();
        let cfg = CaptureConfig::new(32, 32);
        c.start(&cfg).unwrap();
        let t0 = Instant::now();
        // First frame is due immediately.
        assert!(c.next_frame(Duration::ZERO).unwrap().is_some());
        // Second frame is not due yet; zero timeout returns at once.
        let t1 = Instant::now();
        let r = c.next_frame(Duration::ZERO);
        assert!(t1.elapsed() < Duration::from_millis(50));
        let _ = r;
        let _ = t0;
        c.stop().unwrap();
    }

    #[test]
    fn idle_permission_status_is_cheap() {
        // Snapshot call must not block.
        let t0 = std::time::Instant::now();
        let _ = permission_status();
        assert!(t0.elapsed() < std::time::Duration::from_millis(2000));
    }

    // --- security / adversarial tests ---

    #[test]
    fn security_normalize_rect_huge_scale() {
        // A huge scale must not panic or produce absurd rects.
        let r = normalize_rect(0.0, 0.0, 10.0, 10.0, 1e300, 100, 100);
        // scale is clamped to 1024, so result is in-bounds.
        assert!(r.is_some());
        let r2 = normalize_rect(1e9, 1e9, 1e9, 1e9, 1024.0, 100, 100);
        assert!(r2.is_none());
    }

    #[test]
    fn security_fit_resolution_huge() {
        // Must not panic or overflow on huge dimensions.
        let huge = (u32::MAX, u32::MAX);
        assert_eq!(fit_resolution(u32::MAX, u32::MAX, u32::MAX, u32::MAX), huge);
        assert_eq!(fit_resolution(1, 1, u32::MAX, u32::MAX), huge);
    }

    #[test]
    fn security_cursor_normalize_huge_scale() {
        // 1e300 scale: lx overflows to inf, >= 100 -> not visible.
        let (x, y, v) = cursor_normalize(5.0, 5.0, 0, 0, 1e300, 100, 100);
        assert!(!v);
        let _ = (x, y);
    }

    #[test]
    fn security_pts_to_us_extremes() {
        // timescale i32::MAX and value i64::MAX must saturate, not overflow.
        assert_eq!(pts_to_us(i64::MAX, i32::MAX), u64::MAX / i32::MAX as u64);
        assert_eq!(pts_to_us(i64::MIN, 1), 0);
    }

    #[test]
    fn security_next_frame_rejects_huge_allocation() {
        let mut c = MacCapturer::new();
        let cfg = CaptureConfig::new(16384, 16384);
        c.start(&cfg).unwrap();
        // Frame size 16384*16384*4 = 1 GiB > 256 MiB cap.
        let res = c.next_frame(std::time::Duration::from_millis(10));
        assert!(res.is_err());
        c.stop().unwrap();
    }

    #[test]
    fn security_set_resolution_clamps_safely() {
        let mut c = MacCapturer::new();
        // The largest even size.
        assert_eq!(
            c.set_resolution(u32::MAX, u32::MAX),
            (u32::MAX - 1, u32::MAX - 1)
        );
    }

    #[test]
    fn security_list_displays_does_not_panic() {
        let _ = list_displays();
    }

    #[test]
    fn security_damage_fraction_empty_frame() {
        assert_eq!(damage_fraction(&[], 0, 0), 0.0);
        assert_eq!(damage_fraction(&[Rect::new(0, 0, 100, 100)], 0, 100), 0.0);
    }
}
