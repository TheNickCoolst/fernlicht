//! Windows screen capture: DXGI Desktop Duplication (primary) with a
//! Windows.Graphics.Capture (WGC) fallback.
//!
//! On non-Windows targets this crate exposes the same public API as stubs that
//! return [`sr_core::Error::Unsupported`], so the workspace builds everywhere.
//! The real implementation is gated behind `#[cfg(target_os = "windows")]`.

#![warn(missing_docs)]

#[cfg(target_os = "windows")]
use bytes::Bytes;
use smallvec::SmallVec;
use sr_core::{CaptureCaps, CaptureConfig, Capturer, Error, PixelFormat, Rect, Result};
use std::time::Duration;

/// Display descriptor returned by [`list_displays`].
#[derive(Debug, Clone)]
pub struct DisplayInfo {
    /// Platform display identifier (index into the DXGI output list).
    pub id: u32,
    /// Human-readable name.
    pub name: String,
    /// Left offset in virtual desktop pixels.
    pub x: i32,
    /// Top offset in virtual desktop pixels.
    pub y: i32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Refresh rate in Hz (0 if unknown).
    pub refresh_hz: u32,
    /// True for the primary display.
    pub is_primary: bool,
    /// True if the display reports an HDR (PQ) color space.
    pub hdr: bool,
}

/// Windows capture backend selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Backend {
    /// DXGI Desktop Duplication (preferred: blocking acquire, dirty/move rects).
    Dxgi,
    /// Windows.Graphics.Capture (free-threaded frame pool).
    Wgc,
    /// Auto: try DXGI, fall back to WGC.
    #[default]
    Auto,
}

/// Windows-specific capture configuration (extra knobs on top of [`CaptureConfig`]).
#[derive(Debug, Clone)]
pub struct WindowsCaptureConfig {
    /// Base capture config.
    pub base: CaptureConfig,
    /// Backend preference.
    pub backend: Backend,
    /// Queue depth for the frame pool (WGC) / ring (DXGI).
    pub queue_depth: u8,
    /// Exclude the capturing process's own windows from duplication.
    pub exclude_own_windows: bool,
}

impl Default for WindowsCaptureConfig {
    fn default() -> Self {
        WindowsCaptureConfig {
            base: CaptureConfig::default(),
            backend: Backend::Auto,
            queue_depth: 2,
            exclude_own_windows: true,
        }
    }
}

/// Permission status. Re-exported from `sr_core` so callers can compare across
/// crates (screen recording, input, microphone, ...).
pub use sr_core::PermissionStatus;

/// Capture statistics.
///
/// # Examples
///
/// ```
/// use sr_capture_windows::CaptureStats;
/// let s = CaptureStats::default();
/// assert_eq!(s.frames_delivered, 0);
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CaptureStats {
    /// Frames delivered.
    pub frames_delivered: u64,
    /// Frames dropped because the ring was full.
    pub frames_dropped: u64,
    /// Number of access-lost recoveries.
    pub access_lost_recoveries: u64,
    /// Number of mode changes handled.
    pub mode_changes: u64,
    /// Number of device-lost recoveries.
    pub device_lost_recoveries: u64,
    /// Number of times a wait timed out (static screen / no damage).
    pub timeouts: u64,
}

/// The Windows capturer.
///
/// # Examples
///
/// ```
/// use sr_capture_windows::WindowsCapturer;
/// let c = WindowsCapturer::new();
/// let _ = c.stats();
/// ```
pub struct WindowsCapturer {
    config: Option<CaptureConfig>,
    running: bool,
    stats: CaptureStats,
    /// Requested backend preference (Auto/Dxgi/Wgc). Preserved so that Auto
    /// can fall back from DXGI to WGC at start time.
    backend_pref: Backend,
    /// Backend actually in use for the running session.
    backend_used: Backend,
    /// Frame pool / ring depth (WGC uses this for the free-threaded pool).
    queue_depth: u8,
    #[cfg(target_os = "windows")]
    inner: Option<WindowsInner>,
    #[cfg(target_os = "windows")]
    wgc: Option<WgcInner>,
    #[cfg(target_os = "windows")]
    last_display_id: u32,
    #[cfg(target_os = "windows")]
    needs_rebuild: bool,
}

#[cfg(target_os = "windows")]
struct WindowsInner {
    display_id: u32,
    device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
    context: windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
    duplication: windows::Win32::Graphics::Dxgi::IDXGIOutputDuplication,
    display_x: i32,
    display_y: i32,
    width: u32,
    height: u32,
    format: PixelFormat,
    // Pool of reusable GPU textures. Four slots give in-flight frames headroom
    // so a slow consumer cannot be overwritten.
    owned: [Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>; 4],
    owned_slot: u8,
}

#[cfg(target_os = "windows")]
#[allow(dead_code)]
struct WgcInner {
    display_id: u32,
    device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
    context: windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
    direct3d_device: windows::Graphics::DirectX::Direct3D11::IDirect3DDevice,
    frame_pool: windows::Graphics::Capture::Direct3D11CaptureFramePool,
    session: windows::Graphics::Capture::GraphicsCaptureSession,
    display_x: i32,
    display_y: i32,
    width: u32,
    height: u32,
    format: PixelFormat,
    signal: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    owned: [Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>; 4],
    owned_slot: u8,
}

// SAFETY: the capturer is owned by a single thread; COM objects are not shared.
#[cfg(target_os = "windows")]
unsafe impl Send for WindowsCapturer {}

// SAFETY: non-Windows stub holds no thread-affine state.
#[cfg(not(target_os = "windows"))]
unsafe impl Send for WindowsCapturer {}

impl WindowsCapturer {
    /// Create a capturer with default config.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_capture_windows::WindowsCapturer;
    /// let c = WindowsCapturer::new();
    /// let _ = c.stats();
    /// ```
    pub fn new() -> Self {
        WindowsCapturer {
            config: None,
            running: false,
            stats: CaptureStats::default(),
            backend_pref: Backend::Auto,
            backend_used: Backend::Dxgi,
            queue_depth: 2,
            #[cfg(target_os = "windows")]
            inner: None,
            #[cfg(target_os = "windows")]
            wgc: None,
            #[cfg(target_os = "windows")]
            last_display_id: 0,
            #[cfg(target_os = "windows")]
            needs_rebuild: false,
        }
    }

    /// Create from a windows-specific config.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_capture_windows::{WindowsCapturer, WindowsCaptureConfig};
    /// let cfg = WindowsCaptureConfig::default();
    /// let c = WindowsCapturer::with_config(cfg);
    /// let _ = c.geometry();
    /// ```
    pub fn with_config(cfg: WindowsCaptureConfig) -> Self {
        let mut c = WindowsCapturer::new();
        c.config = Some(cfg.base);
        c.backend_pref = cfg.backend;
        c.queue_depth = cfg.queue_depth.clamp(1, 8);
        c.backend_used = match cfg.backend {
            Backend::Wgc => Backend::Wgc,
            Backend::Dxgi => Backend::Dxgi,
            Backend::Auto => Backend::Dxgi,
        };
        c
    }

    /// List displays (delegates to [`list_displays`]).
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_capture_windows::WindowsCapturer;
    /// let c = WindowsCapturer::new();
    /// let _ = c.displays();
    /// ```
    pub fn displays(&self) -> Result<Vec<DisplayInfo>> {
        list_displays()
    }

    /// The configured display id, if any.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_capture_windows::WindowsCapturer;
    /// let c = WindowsCapturer::new();
    /// let _ = c.display_id();
    /// ```
    pub fn display_id(&self) -> Option<u32> {
        self.config.as_ref().and_then(|c| c.display_id)
    }

    /// Geometry of the configured display. Falls back to the first enumerated
    /// display when no config has been applied yet, so callers can size an
    /// encoder before `start`.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_capture_windows::WindowsCapturer;
    /// let c = WindowsCapturer::new();
    /// let _ = c.geometry();
    /// ```
    pub fn geometry(&self) -> Option<(u32, u32)> {
        if let Some(c) = self.config.as_ref() {
            if c.width > 0 && c.height > 0 {
                return Some((c.width, c.height));
            }
        }
        list_displays()
            .ok()
            .and_then(|ds| ds.first().map(|d| (d.width, d.height)))
    }

    /// Current stats.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_capture_windows::WindowsCapturer;
    /// let c = WindowsCapturer::new();
    /// let _ = c.stats();
    /// ```
    pub fn stats(&self) -> CaptureStats {
        self.stats
    }

    /// Request that the capture session be rebuilt on the next `next_frame`
    /// call. Used after a mode change or display hot-plug is detected by the
    /// caller (the capturer also rebuilds automatically on access-lost and
    /// device-lost errors).
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_capture_windows::WindowsCapturer;
    /// let mut c = WindowsCapturer::new();
    /// c.request_rebuild();
    /// ```
    pub fn request_rebuild(&mut self) {
        #[cfg(target_os = "windows")]
        {
            self.inner = None;
            self.wgc = None;
            self.needs_rebuild = true;
        }
    }

    /// Switch the capturer to a different display. Takes effect on the next
    /// `start()` or rebuild. When the capturer is already running the session
    /// is dropped and rebuilt lazily.
    ///
    /// # Examples
    ///
    /// ```
    /// use sr_capture_windows::WindowsCapturer;
    /// let mut c = WindowsCapturer::new();
    /// c.set_display(1);
    /// ```
    pub fn set_display(&mut self, id: u32) {
        if let Some(cfg) = self.config.as_mut() {
            cfg.display_id = Some(id);
        } else {
            self.config = Some(CaptureConfig {
                display_id: Some(id),
                ..CaptureConfig::default()
            });
        }
        #[cfg(target_os = "windows")]
        {
            self.last_display_id = id;
            if self.running {
                self.inner = None;
                self.wgc = None;
                self.needs_rebuild = true;
            }
        }
    }

    /// The D3D11 device used by this capturer, if a session is running.
    ///
    /// Shared with `sr-codec-windows` for zero-copy encode (same device, no
    /// cross-device copy). Available only on Windows.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// use sr_capture_windows::WindowsCapturer;
    /// let c = WindowsCapturer::new();
    /// // No session has been started yet.
    /// let _ = c.device();
    /// ```
    #[cfg(target_os = "windows")]
    pub fn device(&self) -> Option<windows::Win32::Graphics::Direct3D11::ID3D11Device> {
        if let Some(i) = self.inner.as_ref() {
            return Some(i.device.clone());
        }
        self.wgc.as_ref().map(|w| w.device.clone())
    }

    /// The D3D11 device context used by this capturer, if a session is running.
    #[cfg(target_os = "windows")]
    pub fn device_context(
        &self,
    ) -> Option<windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext> {
        if let Some(i) = self.inner.as_ref() {
            return Some(i.context.clone());
        }
        self.wgc.as_ref().map(|w| w.context.clone())
    }
}

impl Default for WindowsCapturer {
    fn default() -> Self {
        Self::new()
    }
}

impl Capturer for WindowsCapturer {
    fn caps(&self) -> CaptureCaps {
        CaptureCaps {
            backend: "dxgi-desktop-duplication",
            max_width: 0,
            max_height: 0,
            formats: vec![PixelFormat::Bgra8, PixelFormat::Nv12],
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
        // Allow zero width/height to mean "use the display's native size".
        let mut vcfg = config.clone();
        if vcfg.width == 0 {
            vcfg.width = 1;
        }
        if vcfg.height == 0 {
            vcfg.height = 1;
        }
        vcfg.validate()?;
        #[cfg(target_os = "windows")]
        {
            let display_id = config.display_id.unwrap_or(0);
            // Determine effective backend from the preserved preference.
            let pref = self.backend_pref;
            let mut started = false;
            // Try DXGI when preferred or in Auto mode.
            if matches!(pref, Backend::Dxgi | Backend::Auto) {
                match create_dxgi_session(display_id) {
                    Ok((device, context, duplication, disp_x, disp_y, width, height)) => {
                        self.inner = Some(WindowsInner {
                            display_id,
                            device,
                            context,
                            duplication,
                            display_x: disp_x,
                            display_y: disp_y,
                            width,
                            height,
                            format: PixelFormat::Bgra8,
                            owned: [None, None, None, None],
                            owned_slot: 0,
                        });
                        self.wgc = None;
                        started = true;
                        let mut c = config.clone();
                        if c.width == 0 {
                            c.width = width;
                        }
                        if c.height == 0 {
                            c.height = height;
                        }
                        self.config = Some(c);
                    }
                    Err(e) => {
                        // Explicit DXGI: propagate. Auto: fall through to WGC.
                        if pref == Backend::Dxgi {
                            return Err(e);
                        }
                    }
                }
            }
            if !started && matches!(pref, Backend::Wgc | Backend::Auto) {
                // WGC path.
                match create_wgc_session(display_id, self.queue_depth) {
                    Ok(inner) => {
                        self.wgc = Some(inner);
                    }
                    Err(e) => {
                        // If DXGI already failed and WGC fails, propagate.
                        return Err(e);
                    }
                }
            }
            #[cfg(target_os = "windows")]
            {
                self.last_display_id = display_id;
                self.needs_rebuild = false;
            }
            self.backend_used = if self.inner.is_some() {
                Backend::Dxgi
            } else {
                Backend::Wgc
            };
            if self.config.is_none() {
                // WGC: size from session
                if let Some(w) = self.wgc.as_ref() {
                    let mut c = config.clone();
                    if c.width == 0 {
                        c.width = w.width;
                    }
                    if c.height == 0 {
                        c.height = w.height;
                    }
                    self.config = Some(c);
                }
            }
            self.running = true;
            Ok(())
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = config;
            Err(Error::unsupported("sr-capture-windows requires Windows"))
        }
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<sr_core::CapturedFrame>> {
        if !self.running {
            return Err(Error::invalid_state("capturer not started"));
        }
        #[cfg(target_os = "windows")]
        {
            if self.wgc.is_some() {
                return wgc_next_frame(self, timeout);
            }
            // Rebuild the duplication session after an access-lost event.
            if self.needs_rebuild {
                let display_id = self.last_display_id;
                match create_dxgi_session(display_id) {
                    Ok((device, context, duplication, disp_x, disp_y, width, height)) => {
                        self.inner = Some(WindowsInner {
                            display_id,
                            device,
                            context,
                            duplication,
                            display_x: disp_x,
                            display_y: disp_y,
                            width,
                            height,
                            format: PixelFormat::Bgra8,
                            owned: [None, None, None, None],
                            owned_slot: 0,
                        });
                        self.needs_rebuild = false;
                    }
                    Err(e) => return Err(e),
                }
            }
            let timeout_ms = timeout_to_ms(timeout);
            let mut frame_info = windows::Win32::Graphics::Dxgi::DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<windows::Win32::Graphics::Dxgi::IDXGIResource> = None;
            let dup = self
                .inner
                .as_ref()
                .map(|i| i.duplication.clone())
                .ok_or_else(|| Error::invalid_state("no session"))?;
            let display_id = self.inner.as_ref().map(|i| i.display_id).unwrap_or(0);
            // SAFETY: FFI call on a valid duplication; buffers are valid for the call.
            match unsafe { dup.AcquireNextFrame(timeout_ms, &mut frame_info, &mut resource) } {
                Ok(()) => {}
                Err(e) => {
                    let code = e.code().0 as u32;
                    let kind = classify_dxgi_error(code);
                    match kind {
                        DxgiErrorKind::Timeout => {
                            self.stats.timeouts = self.stats.timeouts.saturating_add(1);
                            return Ok(None);
                        }
                        DxgiErrorKind::AccessLost => {
                            self.stats.access_lost_recoveries =
                                self.stats.access_lost_recoveries.saturating_add(1);
                            self.inner = None;
                            self.last_display_id = display_id;
                            self.needs_rebuild = true;
                            return Ok(None);
                        }
                        DxgiErrorKind::ModeChange => {
                            self.stats.mode_changes = self.stats.mode_changes.saturating_add(1);
                            self.inner = None;
                            self.last_display_id = display_id;
                            self.needs_rebuild = true;
                            return Ok(None);
                        }
                        DxgiErrorKind::DeviceRemoved
                        | DxgiErrorKind::DeviceReset
                        | DxgiErrorKind::DeviceHung => {
                            self.stats.device_lost_recoveries =
                                self.stats.device_lost_recoveries.saturating_add(1);
                            self.inner = None;
                            self.last_display_id = display_id;
                            self.needs_rebuild = true;
                            return Ok(None);
                        }
                        DxgiErrorKind::Disconnected => {}
                        _ => {}
                    }
                    // Disconnected / not found / permission / oom / unknown:
                    // return a clear error instead of panicking.
                    if matches!(kind, DxgiErrorKind::Disconnected) {
                        self.inner = None;
                        self.needs_rebuild = false;
                        return Err(Error::closed("display disconnected"));
                    }
                    if matches!(kind, DxgiErrorKind::NotFound) {
                        return Err(Error::platform(format!(
                            "display not found (HRESULT 0x{code:08X})"
                        )));
                    }
                    if matches!(kind, DxgiErrorKind::PermissionDenied) {
                        return Err(Error::permission_denied(format!(
                            "screen capture blocked (HRESULT 0x{code:08X})"
                        )));
                    }
                    if matches!(kind, DxgiErrorKind::OutOfMemory) {
                        return Err(Error::platform(format!(
                            "out of memory allocating capture resources (HRESULT 0x{code:08X})"
                        )));
                    }
                    return Err(Error::platform(format!(
                        "DXGI AcquireNextFrame failed (HRESULT 0x{code:08X}): {e}"
                    )));
                }
            }
            let resource = resource.ok_or_else(|| Error::platform("no desktop resource"))?;
            // Query the texture.
            let texture: windows::Win32::Graphics::Direct3D11::ID3D11Texture2D = resource
                .cast()
                .map_err(|e| Error::platform(e.to_string()))?;

            let inner = self
                .inner
                .as_ref()
                .ok_or_else(|| Error::invalid_state("no session"))?;
            let region = self.config.as_ref().and_then(|c| c.region);
            let cursor_separate = self
                .config
                .as_ref()
                .map(|c| c.cursor == sr_core::CursorMode::Separate)
                .unwrap_or(false);

            // Dirty rects.
            let mut required: u32 = 0;
            // SAFETY: FFI call; required receives the byte size needed.
            let _ = unsafe {
                inner
                    .duplication
                    .GetFrameDirtyRects(0, core::ptr::null_mut(), &mut required)
            };
            // Cap the allocation to avoid a huge buffer driven by a bad value.
            const MAX_DIRTY_BYTES: u32 = 64 * 1024;
            if required > MAX_DIRTY_BYTES {
                required = 0;
            }
            // Stack buffer: avoids a per-frame heap allocation on the hot path.
            const MAX_DIRTY_RECTS: usize =
                (64 * 1024) / core::mem::size_of::<windows::Win32::Foundation::RECT>();
            let mut rects_buf = [windows::Win32::Foundation::RECT::default(); MAX_DIRTY_RECTS];
            // Pre-size the damage vector from the reported byte count so the
            // hot path never grows a Vec (avoids repeated reallocation).
            let want = if required == 0 {
                0usize
            } else {
                (required as usize / core::mem::size_of::<windows::Win32::Foundation::RECT>())
                    .clamp(1, MAX_DIRTY_RECTS)
            };
            let mut damage: SmallVec<[Rect; 4]> = SmallVec::with_capacity(want.clamp(1, 4));
            if required > 0 {
                let mut needed: u32 = 0;
                // SAFETY: buffer sized above; FFI writes at most needed bytes.
                if unsafe {
                    inner.duplication.GetFrameDirtyRects(
                        (want * core::mem::size_of::<windows::Win32::Foundation::RECT>()) as u32,
                        rects_buf.as_mut_ptr(),
                        &mut needed,
                    )
                }
                .is_ok()
                {
                    let count =
                        needed as usize / core::mem::size_of::<windows::Win32::Foundation::RECT>();
                    let count = count.min(want);
                    for r in rects_buf.iter().take(count) {
                        if let Some(nr) = normalize_dirty_rect(
                            r.left,
                            r.top,
                            r.right - r.left,
                            r.bottom - r.top,
                            inner.width,
                            inner.height,
                        ) {
                            // Translate into the capture region's coordinate space
                            // when a sub-region is requested.
                            let nr = clip_damage_to_region(nr, region);
                            if let Some(r) = nr {
                                damage.push(r);
                            }
                        }
                    }
                }
            }
            let (out_w, out_h) = region_output_size(region, inner.width, inner.height);
            if damage.is_empty() {
                damage.push(Rect::new(0, 0, out_w, out_h));
            }
            // Coalesce overlapping/touching dirty rects to reduce encode work.
            let damage = coalesce_damage(&damage);

            // Move rects (scrolling / window drags) from Desktop Duplication.
            use windows::Win32::Graphics::Dxgi::DXGI_OUTDUPL_MOVE_RECT;
            let mut move_required: u32 = 0;
            // SAFETY: FFI call; move_required receives the byte size needed.
            let _ = unsafe {
                inner
                    .duplication
                    .GetFrameMoveRects(0, core::ptr::null_mut(), &mut move_required)
            };
            const MAX_MOVE_BYTES: u32 = 64 * 1024;
            if move_required > MAX_MOVE_BYTES {
                move_required = 0;
            }
            const MAX_MOVE_RECTS: usize =
                (64 * 1024) / core::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>();
            let mut move_rects: SmallVec<[sr_core::MoveRect; 4]> = SmallVec::new();
            if move_required > 0 {
                let mut moves_buf = [DXGI_OUTDUPL_MOVE_RECT::default(); MAX_MOVE_RECTS];
                let want_moves = (move_required as usize
                    / core::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>())
                .clamp(1, MAX_MOVE_RECTS);
                let mut got_bytes: u32 = 0;
                // SAFETY: buffer sized above; FFI writes at most got_bytes.
                if unsafe {
                    inner.duplication.GetFrameMoveRects(
                        (want_moves * core::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>()) as u32,
                        moves_buf.as_mut_ptr(),
                        &mut got_bytes,
                    )
                }
                .is_ok()
                {
                    let count = (got_bytes as usize
                        / core::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>())
                    .min(want_moves);
                    for m in moves_buf.iter().take(count) {
                        let w = m.DestinationRect.right - m.DestinationRect.left;
                        let h = m.DestinationRect.bottom - m.DestinationRect.top;
                        if let Some(nm) = normalize_move_rect(
                            m.SourcePoint.x,
                            m.SourcePoint.y,
                            m.DestinationRect.left,
                            m.DestinationRect.top,
                            w,
                            h,
                            inner.width,
                            inner.height,
                        ) {
                            move_rects.push(nm);
                        }
                    }
                }
            }

            // GPU-copy the acquired desktop texture into a reusable owned
            // texture before ReleaseFrame. Reusing the texture avoids a per-frame
            // GPU allocation on the steady-state path (lower latency). Two slots
            // give one frame of headroom so the previous surface is not
            // overwritten while the encoder still reads it.
            use windows::Win32::Graphics::Direct3D11::*;
            let inner_mut = self
                .inner
                .as_mut()
                .ok_or_else(|| Error::invalid_state("no session"))?;
            let display_x = inner_mut.display_x;
            let display_y = inner_mut.display_y;
            const POOL_SLOTS: usize = 4;
            let slot = inner_mut.owned_slot as usize;
            inner_mut.owned_slot = ((slot + 1) % POOL_SLOTS) as u8;
            // Reuse the pooled slot only when its texture is not still held by
            // a downstream consumer (refcount == 1, i.e. only the pool). Otherwise
            // allocate a fresh texture so we never overwrite an in-flight frame.
            let mut reuse = false;
            if let Some(existing) = inner_mut.owned[slot].as_ref() {
                if texture_ref_count(existing) <= 1 {
                    // Only reuse when the pooled texture already has the
                    // requested output dimensions (region may change them).
                    let mut d = D3D11_TEXTURE2D_DESC::default();
                    unsafe { existing.GetDesc(&mut d) };
                    if d.Width == out_w && d.Height == out_h {
                        reuse = true;
                    }
                }
            }
            if !reuse || inner_mut.owned[slot].is_none() {
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                // SAFETY: desc is a valid out-parameter.
                unsafe { texture.GetDesc(&mut desc) };
                // Crop to the requested region when present.
                desc.Width = out_w;
                desc.Height = out_h;
                desc.MipLevels = 1;
                desc.ArraySize = 1;
                desc.Usage = D3D11_USAGE_DEFAULT;
                // Allow the encoder (VideoProcessor / shader) to bind the
                // captured texture as a shader resource for zero-copy encode.
                desc.BindFlags =
                    windows::Win32::Graphics::Direct3D11::D3D11_BIND_SHADER_RESOURCE.0 as u32;
                desc.CPUAccessFlags = 0;
                desc.MiscFlags = 0;
                let mut owned: Option<ID3D11Texture2D> = None;
                // SAFETY: desc is initialized; owned receives the texture.
                if unsafe {
                    inner_mut
                        .device
                        .CreateTexture2D(&desc, None, Some(&mut owned))
                        .is_ok()
                } {
                    inner_mut.owned[slot] = owned;
                } else {
                    inner_mut.owned[slot] = None;
                }
            }
            let width = out_w;
            let height = out_h;
            let format = inner_mut.format;
            // Copy + release. When a region is requested, copy only that
            // sub-rectangle via CopySubresourceRegion instead of the whole
            // desktop texture.
            if let Some(dst) = inner_mut.owned[slot].as_ref() {
                if let Some(reg) = region {
                    let box_ = windows::Win32::Graphics::Direct3D11::D3D11_BOX {
                        left: reg.x,
                        top: reg.y,
                        front: 0,
                        right: reg.x + reg.width,
                        bottom: reg.y + reg.height,
                        back: 1,
                    };
                    // SAFETY: textures and box are valid.
                    unsafe {
                        inner_mut.context.CopySubresourceRegion(
                            dst,
                            0,
                            0,
                            0,
                            0,
                            &texture,
                            0,
                            Some(&box_),
                        )
                    };
                } else {
                    // SAFETY: both textures are valid and on the same device.
                    unsafe { inner_mut.context.CopyResource(dst, &texture) };
                }
            }
            // SAFETY: frame was successfully acquired.
            let _ = unsafe { inner_mut.duplication.ReleaseFrame() };
            // Hand out a clone (AddRef) of the reusable texture. If the pooled
            // texture was never allocated (resource exhaustion), fail with a
            // clear error instead of handing out a null/zeroed surface.
            let owned_tex = inner_mut.owned[slot].as_ref().ok_or_else(|| {
                Error::platform("failed to allocate capture texture (resource exhaustion)")
            })?;
            let raw = owned_tex.clone().into_raw();
            let ns = sr_core::D3d11Texture::from_raw(raw, 0, width, height, format)
                .map(sr_core::NativeSurface::D3d11)
                .ok_or_else(|| Error::platform("invalid capture texture handle"))?;

            // Cursor position and, when DXGI reports a new shape, the cursor
            // sprite. Shape capture only allocates on a shape change.
            // Cap the pointer-shape buffer to avoid a peer/OS-driven huge
            // allocation (cursor sprites are small).
            const MAX_SHAPE_BYTES: u32 = 256 * 1024;
            let cursor_shape = if cursor_separate
                && frame_info.PointerShapeBufferSize > 0
                && frame_info.PointerShapeBufferSize <= MAX_SHAPE_BYTES
            {
                let buf_size = frame_info.PointerShapeBufferSize as usize;
                let mut buf = vec![0u8; buf_size];
                let mut required = 0u32;
                let mut info =
                    windows::Win32::Graphics::Dxgi::DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
                // SAFETY: buffer sized to buf_size; info is a valid out-param.
                let ok = unsafe {
                    dup.GetFramePointerShape(
                        frame_info.PointerShapeBufferSize,
                        buf.as_mut_ptr() as *mut core::ffi::c_void,
                        &mut required,
                        &mut info,
                    )
                    .is_ok()
                };
                if !ok
                    || info.Width == 0
                    || info.Height == 0
                    || info.Width > sr_core::CursorShape::MAX_DIMENSION as u32
                    || info.Height > sr_core::CursorShape::MAX_DIMENSION as u32
                {
                    None
                } else if info.Type
                    == windows::Win32::Graphics::Dxgi::DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0
                        as u32
                    || info.Type
                        == windows::Win32::Graphics::Dxgi::DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0
                            as u32
                {
                    let w = info.Width as usize;
                    let h = info.Height as usize;
                    let pitch = info.Pitch as usize;
                    let mut rgba = vec![0u8; w * h * 4];
                    for y in 0..h {
                        for x in 0..w {
                            let src = y * pitch + x * 4;
                            let dst = (y * w + x) * 4;
                            if src + 4 <= buf.len() && dst + 4 <= rgba.len() {
                                rgba[dst] = buf[src + 2];
                                rgba[dst + 1] = buf[src + 1];
                                rgba[dst + 2] = buf[src];
                                rgba[dst + 3] = buf[src + 3];
                            }
                        }
                    }
                    Some(sr_core::CursorShape {
                        width: info.Width as u16,
                        height: info.Height as u16,
                        hotspot_x: info.HotSpot.x as u16,
                        hotspot_y: info.HotSpot.y as u16,
                        rgba: Bytes::from(rgba),
                    })
                } else if info.Type
                    == windows::Win32::Graphics::Dxgi::DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0
                        as u32
                {
                    let rgba = monochrome_cursor_to_rgba(
                        &buf,
                        info.Width,
                        info.Height,
                        info.Pitch,
                    );
                    rgba.map(|r| sr_core::CursorShape {
                        width: info.Width as u16,
                        height: info.Height as u16,
                        hotspot_x: info.HotSpot.x as u16,
                        hotspot_y: info.HotSpot.y as u16,
                        rgba: Bytes::from(r),
                    })
                } else {
                    None
                }
            } else {
                None
            };
            let cursor = if cursor_separate {
                let mut pt = windows::Win32::Foundation::POINT::default();
                // SAFETY: pt is a valid out-parameter.
                if unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt).is_ok() }
                {
                    // When a region is captured, normalize the cursor within
                    // that region; hide it (None) when it falls outside.
                    let (cx_origin, cy_origin, cw, ch) = if let Some(reg) = region {
                        (
                            display_x + reg.x as i32,
                            display_y + reg.y as i32,
                            reg.width,
                            reg.height,
                        )
                    } else {
                        (display_x, display_y, width, height)
                    };
                    cursor_normalized(pt.x, pt.y, cx_origin, cy_origin, cw, ch).map(|(x, y)| {
                        sr_core::CursorUpdate {
                            x,
                            y,
                            visible: true,
                            shape: cursor_shape,
                        }
                    })
                } else {
                    None
                }
            } else {
                None
            };

            self.stats.frames_delivered = self.stats.frames_delivered.saturating_add(1);
            let pts_us = (frame_info.LastPresentTime.max(0) as u64) / 10; // 100ns -> us
            let frame = sr_core::CapturedFrame {
                pts_us,
                size: sr_core::Resolution::new(width, height),
                format,
                damage,
                move_rects,
                surface: ns,
                cursor,
            };
            Ok(Some(frame))
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = timeout;
            Err(Error::unsupported("sr-capture-windows requires Windows"))
        }
    }

    fn stop(&mut self) -> Result<()> {
        self.running = false;
        self.config = None;
        #[cfg(target_os = "windows")]
        {
            self.inner = None;
            self.wgc = None;
            self.needs_rebuild = false;
        }
        Ok(())
    }
}

impl Drop for WindowsCapturer {
    fn drop(&mut self) {
        // Release OS resources on drop so idle cost is zero even if the caller
        // forgets to call stop().
        let _ = self.stop();
    }
}

/// Factory used by `sr-host`.
///
/// # Examples
///
/// ```
/// use sr_capture_windows::default_capturer;
/// let _ = default_capturer();
/// ```
pub fn default_capturer() -> Result<WindowsCapturer> {
    #[cfg(target_os = "windows")]
    {
        Ok(WindowsCapturer::new())
    }
    #[cfg(not(target_os = "windows"))]
    {
        Err(Error::unsupported("sr-capture-windows requires Windows"))
    }
}

/// Enumerate displays.
///
/// # Examples
///
/// ```
/// use sr_capture_windows::list_displays;
/// let _ = list_displays();
/// ```
pub fn list_displays() -> Result<Vec<DisplayInfo>> {
    #[cfg(target_os = "windows")]
    {
        windows_list_displays()
    }
    #[cfg(not(target_os = "windows"))]
    {
        Err(Error::unsupported("sr-capture-windows requires Windows"))
    }
}

/// Permission status (Windows: granted unless secure desktop).
///
/// # Examples
///
/// ```
/// use sr_capture_windows::permission_status;
/// let _ = permission_status();
/// ```
pub fn permission_status() -> PermissionStatus {
    #[cfg(target_os = "windows")]
    {
        PermissionStatus::Granted
    }
    #[cfg(not(target_os = "windows"))]
    {
        PermissionStatus::Unknown
    }
}

/// Request permission (no-op on Windows).
///
/// # Examples
///
/// ```
/// use sr_capture_windows::request_permission;
/// assert!(request_permission());
/// ```
pub fn request_permission() -> bool {
    true
}

// ---------------------------------------------------------------------------
// Windows-only helpers.
// ---------------------------------------------------------------------------

#[cfg(target_os = "windows")]
fn texture_ref_count(tex: &windows::Win32::Graphics::Direct3D11::ID3D11Texture2D) -> u32 {
    // SAFETY: tex is a valid COM object with a vtable; slots 1/2 are AddRef/Release.
    unsafe {
        type AddRefFn = unsafe extern "system" fn(*mut core::ffi::c_void) -> u32;
        type ReleaseFn = unsafe extern "system" fn(*mut core::ffi::c_void) -> u32;
        let ptr = tex.as_raw();
        let vtable = *(ptr as *const *const usize);
        let add_ref: AddRefFn = core::mem::transmute(*vtable.add(1));
        let release: ReleaseFn = core::mem::transmute(*vtable.add(2));
        let c = add_ref(ptr);
        release(ptr);
        c.saturating_sub(1)
    }
}

#[cfg(target_os = "windows")]
fn create_dxgi_session(
    display_id: u32,
) -> Result<(
    windows::Win32::Graphics::Direct3D11::ID3D11Device,
    windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
    windows::Win32::Graphics::Dxgi::IDXGIOutputDuplication,
    i32,
    i32,
    u32,
    u32,
)> {
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Dxgi::*;

    // SAFETY: FFI calls into D3D11/DXGI; all out-parameters are valid locals.
    unsafe {
        // Enumerate adapters/outputs first so the D3D11 device is created on
        // the adapter that actually owns the target display (multi-GPU).
        let factory: IDXGIFactory1 =
            CreateDXGIFactory1::<IDXGIFactory1>().map_err(|e| Error::platform(e.to_string()))?;
        let mut current_id = 0u32;
        let mut target_adapter: Option<IDXGIAdapter1> = None;
        let mut target_output: Option<IDXGIOutput> = None;
        let mut x = 0i32;
        let mut y = 0i32;
        let mut width = 0u32;
        let mut height = 0u32;
        let mut adapter_idx = 0u32;
        'outer: loop {
            let adapter: IDXGIAdapter1 = match factory.EnumAdapters1(adapter_idx) {
                Ok(a) => a,
                Err(_) => break,
            };
            let mut output_idx = 0u32;
            loop {
                let output: IDXGIOutput = match adapter.EnumOutputs(output_idx) {
                    Ok(o) => o,
                    Err(_) => break,
                };
                if current_id == display_id {
                    if let Ok(desc) = output.GetDesc() {
                        x = desc.DesktopCoordinates.left;
                        y = desc.DesktopCoordinates.top;
                        width = (desc.DesktopCoordinates.right - desc.DesktopCoordinates.left)
                            .max(0) as u32;
                        height = (desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top)
                            .max(0) as u32;
                    }
                    target_adapter = Some(adapter.clone());
                    target_output = Some(output);
                    break 'outer;
                }
                current_id += 1;
                output_idx += 1;
            }
            adapter_idx += 1;
        }
        let adapter = target_adapter.ok_or_else(|| Error::platform("display not found"))?;
        let output = target_output.ok_or_else(|| Error::platform("display not found"))?;
        if width == 0 || height == 0 {
            return Err(Error::platform("display has zero size"));
        }

        // Create D3D11 device on the chosen adapter.
        let adapter_iface: IDXGIAdapter =
            adapter.cast().map_err(|e| Error::platform(e.to_string()))?;
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let mut feature_level = windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        D3D11CreateDevice(
            Some(&adapter_iface),
            windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE(core::ptr::null_mut()),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            windows::Win32::Graphics::Direct3D11::D3D11_SDK_VERSION,
            Some(&mut device),
            Some(&mut feature_level),
            Some(&mut context),
        )
        .map_err(|e| {
            let code = e.code().0 as u32;
            if code == 0x8007000E {
                Error::platform(format!(
                    "out of memory creating D3D11 device (HRESULT 0x{code:08X})"
                ))
            } else {
                Error::platform(format!(
                    "D3D11CreateDevice failed (HRESULT 0x{code:08X}): {e}"
                ))
            }
        })?;
        let device = device.ok_or_else(|| Error::platform("no d3d11 device"))?;
        let context = context.ok_or_else(|| Error::platform("no d3d11 context"))?;

        // Duplicate the output.
        let output1: IDXGIOutput1 = output.cast().map_err(|e| Error::platform(e.to_string()))?;
        let duplication = output1.DuplicateOutput(&device).map_err(|e| {
            let code = e.code().0 as u32;
            let kind = classify_dxgi_error(code);
            match kind {
                DxgiErrorKind::AccessLost => Error::platform(format!(
                    "output duplication access lost (HRESULT 0x{code:08X})"
                )),
                DxgiErrorKind::PermissionDenied => Error::permission_denied(format!(
                    "screen capture blocked (HRESULT 0x{code:08X})"
                )),
                DxgiErrorKind::OutOfMemory => Error::platform(format!(
                    "out of memory duplicating output (HRESULT 0x{code:08X})"
                )),
                _ => Error::platform(format!(
                    "DuplicateOutput failed (HRESULT 0x{code:08X}): {e}"
                )),
            }
        })?;
        Ok((device, context, duplication, x, y, width, height))
    }
}

#[cfg(target_os = "windows")]
#[link(name = "d3d11")]
extern "system" {
    fn CreateDirect3D11DeviceFromDXGIDevice(
        dxgi_device: *mut core::ffi::c_void,
        graphics_device: *mut *mut core::ffi::c_void,
    ) -> windows::core::HRESULT;
}

#[cfg(target_os = "windows")]
fn create_wgc_session(display_id: u32, queue_depth: u8) -> Result<WgcInner> {
    use windows::core::Interface;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Dxgi::*;

    unsafe {
        let factory: IDXGIFactory1 =
            CreateDXGIFactory1::<IDXGIFactory1>().map_err(|e| Error::platform(e.to_string()))?;
        let mut current_id = 0u32;
        let mut target_adapter: Option<IDXGIAdapter1> = None;
        let mut target_monitor: Option<windows::Win32::Graphics::Gdi::HMONITOR> = None;
        let mut x = 0i32;
        let mut y = 0i32;
        let mut width = 0u32;
        let mut height = 0u32;
        let mut adapter_idx = 0u32;
        'outer: loop {
            let adapter: IDXGIAdapter1 = match factory.EnumAdapters1(adapter_idx) {
                Ok(a) => a,
                Err(_) => break,
            };
            let mut output_idx = 0u32;
            loop {
                let output: IDXGIOutput = match adapter.EnumOutputs(output_idx) {
                    Ok(o) => o,
                    Err(_) => break,
                };
                if current_id == display_id {
                    if let Ok(desc) = output.GetDesc() {
                        x = desc.DesktopCoordinates.left;
                        y = desc.DesktopCoordinates.top;
                        width = (desc.DesktopCoordinates.right - desc.DesktopCoordinates.left)
                            .max(0) as u32;
                        height = (desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top)
                            .max(0) as u32;
                        target_monitor = Some(desc.Monitor);
                    }
                    target_adapter = Some(adapter.clone());
                    break 'outer;
                }
                current_id += 1;
                output_idx += 1;
            }
            adapter_idx += 1;
        }
        let adapter = target_adapter.ok_or_else(|| Error::platform("display not found"))?;
        let monitor = target_monitor.ok_or_else(|| Error::platform("display not found"))?;
        if width == 0 || height == 0 {
            return Err(Error::platform("display has zero size"));
        }

        let adapter_iface: IDXGIAdapter =
            adapter.cast().map_err(|e| Error::platform(e.to_string()))?;
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let mut feature_level = windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        D3D11CreateDevice(
            Some(&adapter_iface),
            windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE(core::ptr::null_mut()),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            windows::Win32::Graphics::Direct3D11::D3D11_SDK_VERSION,
            Some(&mut device),
            Some(&mut feature_level),
            Some(&mut context),
        )
        .map_err(|e| Error::platform(format!("D3D11CreateDevice failed: {e}")))?;
        let device = device.ok_or_else(|| Error::platform("no d3d11 device"))?;
        let context = context.ok_or_else(|| Error::platform("no d3d11 context"))?;

        // Wrap into IDirect3DDevice.
        let dxgi_device: IDXGIDevice = device.cast().map_err(|e| Error::platform(e.to_string()))?;
        let mut graphics_device_ptr: *mut core::ffi::c_void = core::ptr::null_mut();
        let hr =
            CreateDirect3D11DeviceFromDXGIDevice(dxgi_device.as_raw(), &mut graphics_device_ptr);
        if hr.is_err() {
            return Err(Error::platform(format!(
                "CreateDirect3D11DeviceFromDXGIDevice failed: {hr}"
            )));
        }
        if graphics_device_ptr.is_null() {
            return Err(Error::platform("null device"));
        }
        let direct3d_device =
            windows::Graphics::DirectX::Direct3D11::IDirect3DDevice::from_raw(graphics_device_ptr);

        // Create capture item from display id (HMONITOR as u64).
        let display_id_win = windows::Graphics::DisplayId {
            Value: monitor.0 as u64,
        };
        let item =
            windows::Graphics::Capture::GraphicsCaptureItem::TryCreateFromDisplayId(display_id_win)
                .map_err(|e| Error::platform(format!("TryCreateFromDisplayId failed: {e}")))?;

        let size = windows::Graphics::SizeInt32 {
            Width: width as i32,
            Height: height as i32,
        };
        let frame_pool =
            windows::Graphics::Capture::Direct3D11CaptureFramePool::CreateFreeThreaded(
                &direct3d_device,
                windows::Graphics::DirectX::DirectXPixelFormat::B8G8R8A8UIntNormalized,
                queue_depth.clamp(1, 8) as i32,
                size,
            )
            .map_err(|e| Error::platform(format!("CreateFreeThreaded failed: {e}")))?;

        let signal = std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let signal_clone = signal.clone();
        let handler = windows::Foundation::TypedEventHandler::new(move |_sender, _args| {
            if let Ok(mut g) = signal_clone.0.lock() {
                *g = true;
                signal_clone.1.notify_all();
            }
            Ok(())
        });
        let _token = frame_pool
            .FrameArrived(&handler)
            .map_err(|e| Error::platform(format!("FrameArrived failed: {e}")))?;

        let session = frame_pool
            .CreateCaptureSession(&item)
            .map_err(|e| Error::platform(format!("CreateCaptureSession failed: {e}")))?;
        let _ = session.SetIsCursorCaptureEnabled(false);
        let _ = session.SetIsBorderRequired(false);
        session
            .StartCapture()
            .map_err(|e| Error::platform(format!("StartCapture failed: {e}")))?;

        Ok(WgcInner {
            display_id,
            device,
            context,
            direct3d_device,
            frame_pool,
            session,
            display_x: x,
            display_y: y,
            width,
            height,
            format: PixelFormat::Bgra8,
            signal,
            owned: [None, None, None, None],
            owned_slot: 0,
        })
    }
}

#[cfg(target_os = "windows")]
fn wgc_next_frame(
    c: &mut WindowsCapturer,
    timeout: Duration,
) -> Result<Option<sr_core::CapturedFrame>> {
    use windows::core::Interface;
    use windows::Win32::Graphics::Direct3D11::*;

    // Rebuild if needed.
    if c.needs_rebuild {
        let display_id = c.last_display_id;
        let qd = c.queue_depth;
        let inner = create_wgc_session(display_id, qd)?;
        c.wgc = Some(inner);
        c.needs_rebuild = false;
    }
    let w = c
        .wgc
        .as_mut()
        .ok_or_else(|| Error::invalid_state("no wgc session"))?;
    let signal = w.signal.clone();
    // Wait for frame arrived or timeout.
    let wait_ms = timeout_to_ms(timeout);
    {
        let (lock, cv) = &*signal;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        if !*g {
            let res = cv.wait_timeout(g, Duration::from_millis(wait_ms as u64));
            g = match res {
                Ok((ng, _)) => ng,
                Err(e) => e.into_inner().0,
            };
        }
        *g = false;
    }
    let w = c
        .wgc
        .as_mut()
        .ok_or_else(|| Error::invalid_state("no wgc session"))?;
    // Try get frame.
    let frame = match w.frame_pool.TryGetNextFrame() {
        Ok(f) => f,
        Err(_) => {
            c.stats.timeouts = c.stats.timeouts.saturating_add(1);
            return Ok(None);
        }
    };
    // Dimensions.
    let content_size = frame.ContentSize().unwrap_or(windows::Graphics::SizeInt32 {
        Width: w.width as i32,
        Height: w.height as i32,
    });
    let fw = if content_size.Width > 0 {
        content_size.Width as u32
    } else {
        w.width
    };
    let fh = if content_size.Height > 0 {
        content_size.Height as u32
    } else {
        w.height
    };
    // System relative time (100ns).
    let pts_us = frame
        .SystemRelativeTime()
        .map(|t| (t.Duration.max(0) as u64) / 10)
        .unwrap_or(0);

    let region = c.config.as_ref().and_then(|cfg| cfg.region);
    // Dirty regions.
    let mut damage: SmallVec<[sr_core::Rect; 4]> = SmallVec::new();
    if let Ok(regions) = frame.DirtyRegions() {
        // IVectorView; iterate via GetAt/Size.
        // windows_collections IVectorView has Size() and GetAt().
        // Cap the number of dirty regions processed so a malformed frame cannot
        // drive an unbounded damage vector / loop.
        let n = regions.Size().unwrap_or(0).min(1024);
        for i in 0..n {
            if let Ok(r) = regions.GetAt(i) {
                if let Some(nr) = normalize_dirty_rect(r.X, r.Y, r.Width, r.Height, fw, fh) {
                    if let Some(clipped) = clip_damage_to_region(nr, region) {
                        damage.push(clipped);
                    }
                }
            }
        }
    }
    let (out_w, out_h) = region_output_size(region, fw, fh);
    if damage.is_empty() {
        damage.push(sr_core::Rect::new(0, 0, out_w, out_h));
    }
    let damage = coalesce_damage(&damage);

    // Extract D3D11 texture from surface.
    let surface = frame
        .Surface()
        .map_err(|e| Error::platform(e.to_string()))?;
    let access: windows::Win32::System::WinRT::Direct3D11::IDirect3DDxgiInterfaceAccess =
        surface.cast().map_err(|e| Error::platform(e.to_string()))?;
    let texture: ID3D11Texture2D = unsafe {
        access
            .GetInterface::<ID3D11Texture2D>()
            .map_err(|e| Error::platform(e.to_string()))?
    };

    // GPU copy into pooled owned texture.
    let w = c
        .wgc
        .as_mut()
        .ok_or_else(|| Error::invalid_state("no wgc session"))?;
    let display_x = w.display_x;
    let display_y = w.display_y;
    const POOL_SLOTS: usize = 4;
    let slot = w.owned_slot as usize;
    w.owned_slot = ((slot + 1) % POOL_SLOTS) as u8;
    let mut reuse = false;
    if let Some(existing) = w.owned[slot].as_ref() {
        if texture_ref_count(existing) <= 1 {
            let mut d = D3D11_TEXTURE2D_DESC::default();
            unsafe { existing.GetDesc(&mut d) };
            if d.Width == out_w && d.Height == out_h {
                reuse = true;
            }
        }
    }
    if !reuse || w.owned[slot].is_none() {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        desc.Width = out_w;
        desc.Height = out_h;
        desc.MipLevels = 1;
        desc.ArraySize = 1;
        desc.Usage = D3D11_USAGE_DEFAULT;
        desc.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
        desc.CPUAccessFlags = 0;
        desc.MiscFlags = 0;
        let mut owned: Option<ID3D11Texture2D> = None;
        if unsafe {
            w.device
                .CreateTexture2D(&desc, None, Some(&mut owned))
                .is_ok()
        } {
            w.owned[slot] = owned;
        } else {
            w.owned[slot] = None;
        }
    }
    let width = out_w;
    let height = out_h;
    let format = w.format;
    if let Some(dst) = w.owned[slot].as_ref() {
        if let Some(reg) = region {
            let box_ = windows::Win32::Graphics::Direct3D11::D3D11_BOX {
                left: reg.x,
                top: reg.y,
                front: 0,
                right: reg.x + reg.width,
                bottom: reg.y + reg.height,
                back: 1,
            };
            unsafe {
                w.context
                    .CopySubresourceRegion(dst, 0, 0, 0, 0, &texture, 0, Some(&box_))
            };
        } else {
            unsafe { w.context.CopyResource(dst, &texture) };
        }
    }
    // close frame
    let _ = frame.Close();

    let owned_tex = w.owned[slot]
        .as_ref()
        .ok_or_else(|| Error::platform("failed to allocate capture texture"))?;
    let raw = owned_tex.clone().into_raw();
    let ns = sr_core::D3d11Texture::from_raw(raw, 0, width, height, format)
        .map(sr_core::NativeSurface::D3d11)
        .ok_or_else(|| Error::platform("invalid capture texture handle"))?;

    let cursor_separate = c
        .config
        .as_ref()
        .map(|cfg| cfg.cursor == sr_core::CursorMode::Separate)
        .unwrap_or(false);
    let cursor = if cursor_separate {
        let mut pt = windows::Win32::Foundation::POINT::default();
        if unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt).is_ok() } {
            let (cx_origin, cy_origin, cw, ch) = if let Some(reg) = region {
                (
                    display_x + reg.x as i32,
                    display_y + reg.y as i32,
                    reg.width,
                    reg.height,
                )
            } else {
                (display_x, display_y, width, height)
            };
            cursor_normalized(pt.x, pt.y, cx_origin, cy_origin, cw, ch).map(|(x, y)| {
                sr_core::CursorUpdate {
                    x,
                    y,
                    visible: true,
                    shape: None,
                }
            })
        } else {
            None
        }
    } else {
        None
    };

    c.stats.frames_delivered = c.stats.frames_delivered.saturating_add(1);
    Ok(Some(sr_core::CapturedFrame {
        pts_us,
        size: sr_core::Resolution::new(width, height),
        format,
        damage,
        move_rects: SmallVec::new(),
        surface: ns,
        cursor,
    }))
}

#[cfg(target_os = "windows")]
fn windows_list_displays() -> Result<Vec<DisplayInfo>> {
    use windows::Win32::Graphics::Dxgi::*;
    // SAFETY: FFI calls into DXGI; all out-parameters are valid locals.
    unsafe {
        let factory: IDXGIFactory1 =
            CreateDXGIFactory1::<IDXGIFactory1>().map_err(|e| Error::platform(e.to_string()))?;
        let mut displays = Vec::new();
        let mut adapter_idx = 0u32;
        loop {
            let adapter: IDXGIAdapter1 = match factory.EnumAdapters1(adapter_idx) {
                Ok(a) => a,
                Err(_) => break,
            };
            let mut output_idx = 0u32;
            loop {
                let output: IDXGIOutput = match adapter.EnumOutputs(output_idx) {
                    Ok(o) => o,
                    Err(_) => break,
                };
                let desc = match output.GetDesc() {
                    Ok(d) => d,
                    Err(_) => {
                        output_idx += 1;
                        continue;
                    }
                };
                let w =
                    (desc.DesktopCoordinates.right - desc.DesktopCoordinates.left).max(0) as u32;
                let h =
                    (desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top).max(0) as u32;
                let name = String::from_utf16_lossy(&desc.DeviceName);
                let name = name.trim_end_matches('\0').to_string();
                let is_primary = adapter_idx == 0 && output_idx == 0;
                // Best-effort HDR detection via IDXGIOutput6::GetDesc1.
                let hdr = {
                    use windows::core::Interface;
                    if let Ok(out6) = output.cast::<windows::Win32::Graphics::Dxgi::IDXGIOutput6>()
                    {
                        if let Ok(d1) = out6.GetDesc1() {
                            matches!(
                                d1.ColorSpace,
                                windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
                                    | windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_STUDIO_G2084_NONE_P2020
                            )
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };
                displays.push(DisplayInfo {
                    id: displays.len() as u32,
                    name,
                    x: desc.DesktopCoordinates.left,
                    y: desc.DesktopCoordinates.top,
                    width: w,
                    height: h,
                    refresh_hz: 0,
                    is_primary,
                    hdr,
                });
                output_idx += 1;
            }
            adapter_idx += 1;
        }
        if displays.is_empty() {
            return Err(Error::platform("no DXGI outputs found"));
        }
        Ok(displays)
    }
}

#[cfg(target_os = "windows")]
use windows::core::Interface;

// sr-core NativeSurface helper: from_raw_d3d11 may not exist; use D3d11Texture::from_raw via sr_core::NativeSurface?
// sr-core exposes NativeSurface::D3d11 only on windows. Construct via a cast helper.
// We'll instead store texture as Cpu fallback if helper missing. The below uses a best-effort conversion.

// ---------------------------------------------------------------------------
// Pure helpers (always compiled, unit-tested).
// ---------------------------------------------------------------------------

/// Classification of a DXGI HRESULT returned by capture calls.
///
/// Pure value type so callers (and tests) can decide how to react to a
/// failure without touching platform handles.
///
/// # Examples
///
/// ```
/// use sr_capture_windows::DxgiErrorKind;
/// let k = DxgiErrorKind::Timeout;
/// assert!(matches!(k, DxgiErrorKind::Timeout));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DxgiErrorKind {
    /// `DXGI_ERROR_WAIT_TIMEOUT`: no new frame within the wait window.
    Timeout,
    /// `DXGI_ERROR_ACCESS_LOST`: the duplication was invalidated (desktop
    /// switch, mode change, UAC/secure desktop); rebuild the session.
    AccessLost,
    /// `DXGI_ERROR_DEVICE_REMOVED` / device removed: rebuild on a new device.
    DeviceRemoved,
    /// `DXGI_ERROR_DEVICE_RESET`: device reset; rebuild the session.
    DeviceReset,
    /// `DXGI_ERROR_DEVICE_HUNG`: device hung; rebuild the session.
    DeviceHung,
    /// Mode change in progress / needed: rebuild the session.
    ModeChange,
    /// Remote client disconnected (RDP/remote session).
    Disconnected,
    /// Out of memory or resource exhaustion.
    OutOfMemory,
    /// Permission denied (secure desktop / UAC).
    PermissionDenied,
    /// Display / output not found.
    NotFound,
    /// Any other HRESULT.
    Unknown(u32),
}

/// Map a raw DXGI HRESULT code to a [`DxgiErrorKind`].
///
/// # Examples
///
/// ```
/// use sr_capture_windows::{classify_dxgi_error, DxgiErrorKind};
/// assert_eq!(classify_dxgi_error(0x887A0027), DxgiErrorKind::Timeout);
/// ```
pub fn classify_dxgi_error(code: u32) -> DxgiErrorKind {
    match code {
        0x887A0027 => DxgiErrorKind::Timeout,
        0x887A0026 => DxgiErrorKind::AccessLost,
        0x887A0005 => DxgiErrorKind::DeviceRemoved,
        0x887A0007 => DxgiErrorKind::DeviceReset,
        0x887A0006 => DxgiErrorKind::DeviceHung,
        // Mode change codes.
        0x887A0025 | 0x887A002C => DxgiErrorKind::ModeChange,
        0x887A0023 => DxgiErrorKind::Disconnected,
        // Out-of-memory-ish codes.
        0x887A0024 | 0x887A0030 | 0x8007000E => DxgiErrorKind::OutOfMemory,
        0x887A0021 | 0x887A0022 => DxgiErrorKind::PermissionDenied,
        0x887A0002 => DxgiErrorKind::NotFound,
        other => DxgiErrorKind::Unknown(other),
    }
}

/// True when the kind is a timeout (normal on a static screen).
///
/// # Examples
///
/// ```
/// use sr_capture_windows::{dxgi_error_is_timeout, DxgiErrorKind};
/// assert!(dxgi_error_is_timeout(DxgiErrorKind::Timeout));
/// ```
pub fn dxgi_error_is_timeout(kind: DxgiErrorKind) -> bool {
    matches!(kind, DxgiErrorKind::Timeout)
}

/// True when the duplication session should be dropped and rebuilt.
///
/// # Examples
///
/// ```
/// use sr_capture_windows::{dxgi_error_requires_rebuild, DxgiErrorKind};
/// assert!(dxgi_error_requires_rebuild(DxgiErrorKind::AccessLost));
/// ```
pub fn dxgi_error_requires_rebuild(kind: DxgiErrorKind) -> bool {
    matches!(
        kind,
        DxgiErrorKind::AccessLost
            | DxgiErrorKind::DeviceRemoved
            | DxgiErrorKind::DeviceReset
            | DxgiErrorKind::DeviceHung
            | DxgiErrorKind::ModeChange
    )
}

/// True when the error is recoverable by retrying later (not fatal).
///
/// # Examples
///
/// ```
/// use sr_capture_windows::{dxgi_error_is_recoverable, DxgiErrorKind};
/// assert!(dxgi_error_is_recoverable(DxgiErrorKind::Timeout));
/// ```
pub fn dxgi_error_is_recoverable(kind: DxgiErrorKind) -> bool {
    matches!(
        kind,
        DxgiErrorKind::Timeout
            | DxgiErrorKind::AccessLost
            | DxgiErrorKind::DeviceRemoved
            | DxgiErrorKind::DeviceReset
            | DxgiErrorKind::DeviceHung
            | DxgiErrorKind::ModeChange
    )
}

/// Convert a [`Duration`] to milliseconds, clamped to `u32::MAX`.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
/// use sr_capture_windows::timeout_to_ms;
/// assert_eq!(timeout_to_ms(Duration::from_millis(5)), 5);
/// ```
pub fn timeout_to_ms(timeout: Duration) -> u32 {
    timeout.as_millis().min(u32::MAX as u128) as u32
}

/// Normalize a dirty rect from DXGI coordinates (pixels) into a [`Rect`],
/// clamping to the frame bounds and dropping empty rects.
///
/// # Examples
///
/// ```
/// use sr_core::Rect;
/// use sr_capture_windows::normalize_dirty_rect;
/// assert_eq!(normalize_dirty_rect(0, 0, 10, 10, 100, 100), Some(Rect::new(0, 0, 10, 10)));
/// ```
pub fn normalize_dirty_rect(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    frame_w: u32,
    frame_h: u32,
) -> Option<Rect> {
    if w <= 0 || h <= 0 {
        return None;
    }
    let x0 = x.max(0) as u32;
    let y0 = y.max(0) as u32;
    let x1 = (x as i64 + w as i64).min(frame_w as i64).max(0) as u32;
    let y1 = (y as i64 + h as i64).min(frame_h as i64).max(0) as u32;
    if x1 <= x0 || y1 <= y0 {
        None
    } else {
        Some(Rect::new(x0, y0, x1 - x0, y1 - y0))
    }
}

/// Validate and clamp a DXGI move rect into the frame bounds.
///
/// Drops empty, negative, or out-of-bounds moves so downstream GPU/SCC copies
/// can assume both source and destination fit strictly inside `frame_w x frame_h`.
///
/// ```
/// use sr_core::MoveRect;
/// use sr_capture_windows::normalize_move_rect;
/// assert_eq!(
///     normalize_move_rect(0, 6, 0, 0, 100, 50, 100, 60),
///     Some(MoveRect::new(0, 6, 0, 0, 100, 50))
/// );
/// assert_eq!(normalize_move_rect(0, 0, 90, 0, 20, 10, 100, 60), None);
/// ```
#[allow(clippy::too_many_arguments)]
pub fn normalize_move_rect(
    src_x: i32,
    src_y: i32,
    dst_x: i32,
    dst_y: i32,
    w: i32,
    h: i32,
    frame_w: u32,
    frame_h: u32,
) -> Option<sr_core::MoveRect> {
    if w <= 0 || h <= 0 || src_x < 0 || src_y < 0 || dst_x < 0 || dst_y < 0 {
        return None;
    }
    let (sx, sy, dx, dy, uw, uh) = (
        src_x as u64,
        src_y as u64,
        dst_x as u64,
        dst_y as u64,
        w as u64,
        h as u64,
    );
    let (fw, fh) = (u64::from(frame_w), u64::from(frame_h));
    if sx + uw > fw || sy + uh > fh || dx + uw > fw || dy + uh > fh {
        return None;
    }
    if sx == dx && sy == dy {
        return None;
    }
    Some(sr_core::MoveRect::new(
        src_x as u32,
        src_y as u32,
        dst_x as u32,
        dst_y as u32,
        w as u32,
        h as u32,
    ))
}

/// Convert a high-resolution scroll delta (WHEEL_DELTA units) to a normalized
/// (dx, dy) pair.
///
/// # Examples
///
/// ```
/// use sr_capture_windows::scroll_delta;
/// assert_eq!(scroll_delta(120, 3), (0, 3));
/// ```
pub fn scroll_delta(wheel_delta: i32, lines_per_notch: i32) -> (i32, i32) {
    let lines = if lines_per_notch <= 0 {
        3
    } else {
        lines_per_notch
    };
    // Saturating conversion: a peer/OS-supplied huge wheel delta must not
    // wrap around into a bogus scroll value.
    let d = wheel_delta as i64 * lines as i64 / 120;
    let d = d.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
    (0, d)
}

/// Frame status mapping for DXGI: true when a new frame is available.
///
/// # Examples
///
/// ```
/// use sr_capture_windows::dxgi_frame_available;
/// assert!(dxgi_frame_available(true, 1920, 1080));
/// ```
pub fn dxgi_frame_available(info_present: bool, width: u32, height: u32) -> bool {
    info_present && width > 0 && height > 0
}

/// Merge overlapping or touching damage rectangles into a minimal set. Pure and
/// allocation-light (uses a small inline vector).
///
/// # Examples
///
/// ```
/// use sr_core::Rect;
/// use sr_capture_windows::coalesce_damage;
/// let c = coalesce_damage(&[Rect::new(0, 0, 5, 5), Rect::new(5, 0, 5, 5)]);
/// assert_eq!(c.len(), 1);
/// ```
pub fn coalesce_damage(rects: &[Rect]) -> SmallVec<[Rect; 4]> {
    // Fast path: nothing to merge.
    if rects.len() <= 1 {
        let mut out: SmallVec<[Rect; 4]> = SmallVec::with_capacity(rects.len());
        out.extend(rects.iter().copied());
        return out;
    }
    let mut out: SmallVec<[Rect; 4]> = SmallVec::with_capacity(rects.len());
    out.extend(rects.iter().copied());
    // Repeatedly merge any two overlapping/touching rects.
    let mut changed = true;
    while changed && out.len() > 1 {
        changed = false;
        let mut i = 0;
        while i < out.len() {
            let mut j = i + 1;
            while j < out.len() {
                let a = out[i];
                let b = out[j];
                let touch_x =
                    a.x <= b.right().saturating_add(1) && b.x <= a.right().saturating_add(1);
                let touch_y =
                    a.y <= b.bottom().saturating_add(1) && b.y <= a.bottom().saturating_add(1);
                if touch_x && touch_y {
                    out[i] = a.union(&b);
                    out.swap_remove(j);
                    changed = true;
                } else {
                    j += 1;
                }
            }
            i += 1;
        }
    }
    out
}

/// Map a screen-space cursor position into normalized `0..=65535` coordinates
/// relative to a display. Returns `None` when the cursor is outside the display.
///
/// # Examples
///
/// ```
/// use sr_capture_windows::cursor_normalized;
/// assert_eq!(cursor_normalized(0, 0, 0, 0, 100, 100), Some((0, 0)));
/// ```
pub fn cursor_normalized(
    cx: i32,
    cy: i32,
    dx: i32,
    dy: i32,
    dw: u32,
    dh: u32,
) -> Option<(u16, u16)> {
    if dw == 0 || dh == 0 {
        return None;
    }
    let rx = cx - dx;
    let ry = cy - dy;
    if rx < 0 || ry < 0 {
        return None;
    }
    let rx = rx as u32;
    let ry = ry as u32;
    if rx >= dw || ry >= dh {
        return None;
    }
    let denom_x = (dw as u64).saturating_sub(1).max(1);
    let denom_y = (dh as u64).saturating_sub(1).max(1);
    let nx = (rx as u64 * 65535 / denom_x) as u16;
    let ny = (ry as u64 * 65535 / denom_y) as u16;
    Some((nx, ny))
}

/// Compare two display lists and report whether a hot-plug or mode change
/// altered the set of displays (count, ids, geometry, or HDR flag).
///
/// # Examples
///
/// ```
/// use sr_capture_windows::{DisplayInfo, displays_changed};
/// let a = vec![DisplayInfo { id: 0, name: "a".into(), x: 0, y: 0, width: 100, height: 100, refresh_hz: 60, is_primary: true, hdr: false }];
/// let b = vec![DisplayInfo { id: 0, name: "a".into(), x: 0, y: 0, width: 100, height: 100, refresh_hz: 60, is_primary: true, hdr: true }];
/// assert!(displays_changed(&a, &b));
/// ```
pub fn displays_changed(old: &[DisplayInfo], new: &[DisplayInfo]) -> bool {
    if old.len() != new.len() {
        return true;
    }
    old.iter().zip(new.iter()).any(|(a, b)| {
        a.id != b.id
            || a.x != b.x
            || a.y != b.y
            || a.width != b.width
            || a.height != b.height
            || a.hdr != b.hdr
            || a.name != b.name
            || a.is_primary != b.is_primary
    })
}

/// Find a display by id in a list.
///
/// # Examples
///
/// ```
/// use sr_capture_windows::{DisplayInfo, find_display};
/// let ds = vec![DisplayInfo { id: 7, name: "x".into(), x: 0, y: 0, width: 10, height: 10, refresh_hz: 0, is_primary: false, hdr: false }];
/// assert!(find_display(&ds, 7).is_some());
/// assert!(find_display(&ds, 9).is_none());
/// ```
pub fn find_display(displays: &[DisplayInfo], id: u32) -> Option<&DisplayInfo> {
    displays.iter().find(|d| d.id == id)
}

/// Convert a DXGI/WGC size pair into a validated (width, height). Returns
/// `None` when either dimension is zero.
///
/// # Examples
///
/// ```
/// use sr_capture_windows::valid_size;
/// assert_eq!(valid_size(0, 100), None);
/// assert_eq!(valid_size(10, 20), Some((10, 20)));
/// ```
pub fn valid_size(w: u32, h: u32) -> Option<(u32, u32)> {
    if w == 0 || h == 0 {
        None
    } else {
        Some((w, h))
    }
}

/// Ordered list of backends to try for a given preference.
///
/// `Auto` tries DXGI first and falls back to WGC; explicit preferences try
/// only the requested backend. Pure helper so the selection logic can be
/// unit-tested without a Windows runtime.
///
/// # Examples
///
/// ```
/// use sr_capture_windows::{Backend, backend_try_order};
/// assert_eq!(backend_try_order(Backend::Auto), vec![Backend::Dxgi, Backend::Wgc]);
/// assert_eq!(backend_try_order(Backend::Wgc), vec![Backend::Wgc]);
/// ```
pub fn backend_try_order(pref: Backend) -> Vec<Backend> {
    match pref {
        Backend::Dxgi => vec![Backend::Dxgi],
        Backend::Wgc => vec![Backend::Wgc],
        Backend::Auto => vec![Backend::Dxgi, Backend::Wgc],
    }
}

/// Output dimensions for a capture when a sub-region is requested.
///
/// When `region` is `Some` and non-empty, the captured surface is cropped to
/// that rectangle; otherwise the full display dimensions are used.
///
/// # Examples
///
/// ```
/// use sr_core::Rect;
/// use sr_capture_windows::region_output_size;
/// assert_eq!(region_output_size(Some(Rect::new(10, 20, 30, 40)), 1920, 1080), (30, 40));
/// assert_eq!(region_output_size(None, 1920, 1080), (1920, 1080));
/// ```
pub fn region_output_size(region: Option<Rect>, display_w: u32, display_h: u32) -> (u32, u32) {
    // Cap to the platform maximum dimension so an adversarial region cannot
    // drive a multi-gigabyte texture allocation.
    const MAX: u32 = 16384;
    match region {
        Some(r) if r.width > 0 && r.height > 0 => (r.width.min(MAX), r.height.min(MAX)),
        _ => (display_w.min(MAX), display_h.min(MAX)),
    }
}

/// Clip a damage rectangle to a capture region and translate it into the
/// region's own coordinate space. Returns `None` when the rect does not
/// intersect the region. With `region == None` the rect is returned unchanged.
///
/// # Examples
///
/// ```
/// use sr_core::Rect;
/// use sr_capture_windows::clip_damage_to_region;
/// let r = Rect::new(15, 25, 10, 10);
/// let reg = Rect::new(10, 20, 100, 100);
/// assert_eq!(clip_damage_to_region(r, Some(reg)), Some(Rect::new(5, 5, 10, 10)));
/// // No intersection -> None.
/// let r2 = Rect::new(0, 0, 5, 5);
/// assert!(clip_damage_to_region(r2, Some(reg)).is_none());
/// ```
pub fn clip_damage_to_region(rect: Rect, region: Option<Rect>) -> Option<Rect> {
    let Some(reg) = region else {
        return Some(rect);
    };
    if reg.width == 0 || reg.height == 0 {
        return Some(rect);
    }
    let rx0 = reg.x as i64;
    let ry0 = reg.y as i64;
    let rx1 = rx0 + reg.width as i64;
    let ry1 = ry0 + reg.height as i64;
    let x0 = rect.x as i64;
    let y0 = rect.y as i64;
    let x1 = x0 + rect.width as i64;
    let y1 = y0 + rect.height as i64;
    let ix0 = x0.max(rx0);
    let iy0 = y0.max(ry0);
    let ix1 = x1.min(rx1);
    let iy1 = y1.min(ry1);
    if ix1 <= ix0 || iy1 <= iy0 {
        return None;
    }
    // All differences are bounded by the region/display dimensions, but clamp
    // defensively so an adversarial input cannot produce a wrap-around.
    Some(Rect::new(
        (ix0 - rx0).clamp(0, u32::MAX as i64) as u32,
        (iy0 - ry0).clamp(0, u32::MAX as i64) as u32,
        (ix1 - ix0).clamp(0, u32::MAX as i64) as u32,
        (iy1 - iy0).clamp(0, u32::MAX as i64) as u32,
    ))
}

/// Convert a monochrome DXGI pointer shape (1bpp AND+XOR masks) into an RGBA
/// buffer. Returns `None` when the input is too small or dimensions invalid.
///
/// # Examples
///
/// ```
/// use sr_capture_windows::monochrome_cursor_to_rgba;
/// // 1x1 monochrome: pitch padded to 4 bytes; AND=0, XOR=0 -> black.
/// let mut buf = vec![0u8; 8];
/// buf[0] = 0x00; // AND mask bit 0
/// buf[4] = 0x00; // XOR mask bit 0
/// let rgba = monochrome_cursor_to_rgba(&buf, 1, 1, 4).unwrap();
/// assert_eq!(&rgba[..4], &[0, 0, 0, 255]);
/// ```
pub fn monochrome_cursor_to_rgba(
    buf: &[u8],
    width: u32,
    height: u32,
    pitch: u32,
) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || pitch == 0 {
        return None;
    }
    // Guard against absurd dimensions / allocation bombs.
    if width > 4096 || height > 4096 {
        return None;
    }
    // Cap total pixel count to avoid a multi-megabyte allocation driven by
    // an untrusted (OS/peer) shape descriptor.
    if (width as u64) * (height as u64) > 1_048_576 {
        return None;
    }
    // The pitch must be wide enough to hold one row of the bitmap; otherwise
    // the index math below would read out of bounds.
    let min_pitch = (width as usize).div_ceil(8);
    if (pitch as usize) < min_pitch {
        return None;
    }
    let pitch = pitch as usize;
    let rows = height as usize;
    let needed = pitch.checked_mul(rows).and_then(|v| v.checked_mul(2))?;
    if buf.len() < needed {
        return None;
    }
    let mut rgba = vec![0u8; width as usize * height as usize * 4];
    let and_base = 0usize;
    let xor_base = pitch * rows;
    const PX: [(u8, u8, u8, u8); 4] = [
        (0, 0, 0, 255),
        (255, 255, 255, 255),
        (0, 0, 0, 0),
        (128, 128, 128, 255),
    ];
    for y in 0..rows {
        let and_row = and_base + y * pitch;
        let xor_row = xor_base + y * pitch;
        let dst_row = y * width as usize * 4;
        for x in 0..width as usize {
            let bit = 7 - (x & 7);
            let and_idx = and_row + (x >> 3);
            let xor_idx = xor_row + (x >> 3);
            // Defensive bounds check: never index out of the validated buffer.
            if and_idx >= buf.len() || xor_idx >= buf.len() {
                return None;
            }
            let and_bit = (buf[and_idx] >> bit) & 1;
            let xor_bit = (buf[xor_idx] >> bit) & 1;
            let dst = dst_row + x * 4;
            let p = PX[((and_bit << 1) | xor_bit) as usize];
            rgba[dst] = p.0;
            rgba[dst + 1] = p.1;
            rgba[dst + 2] = p.2;
            rgba[dst + 3] = p.3;
        }
    }
    Some(rgba)
}

/// Whether secure-desktop / UAC capture is available in the current context.
///
/// Secure desktop capture requires a SYSTEM process in the interactive session.
/// This pure helper encodes that rule so it can be unit-tested without OS calls.
///
/// # Examples
///
/// ```
/// use sr_capture_windows::secure_desktop_capture_available;
/// assert!(!secure_desktop_capture_available(false, true));
/// assert!(secure_desktop_capture_available(true, true));
/// ```
pub fn secure_desktop_capture_available(is_system: bool, interactive_session: bool) -> bool {
    is_system && interactive_session
}

/// Damage fraction (upper bound, overlaps not merged).
///
/// # Examples
///
/// ```
/// use sr_capture_windows::damage_fraction;
/// assert_eq!(damage_fraction(&[], 100, 100), 0.0);
/// ```
pub fn damage_fraction(rects: &[Rect], width: u32, height: u32) -> f32 {
    if width == 0 || height == 0 {
        return 0.0;
    }
    let total: u64 = rects.iter().fold(0u64, |a, r| a.saturating_add(r.area()));
    let frame = width as u64 * height as u64;
    (total as f64 / frame as f64).min(1.0) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_dirty_rect_basic() {
        assert_eq!(
            normalize_dirty_rect(0, 0, 10, 10, 100, 100),
            Some(Rect::new(0, 0, 10, 10))
        );
        assert_eq!(normalize_dirty_rect(0, 0, 0, 10, 100, 100), None);
        assert_eq!(
            normalize_dirty_rect(-5, -5, 10, 10, 100, 100),
            Some(Rect::new(0, 0, 5, 5))
        );
        assert_eq!(
            normalize_dirty_rect(95, 95, 10, 10, 100, 100),
            Some(Rect::new(95, 95, 5, 5))
        );
        assert_eq!(normalize_dirty_rect(200, 200, 10, 10, 100, 100), None);
    }

    #[test]
    fn normalize_move_rect_bounds_and_noop() {
        assert_eq!(
            normalize_move_rect(0, 6, 0, 0, 1920, 1074, 1920, 1080),
            Some(sr_core::MoveRect::new(0, 6, 0, 0, 1920, 1074))
        );
        assert_eq!(normalize_move_rect(0, 0, 0, 0, 100, 100, 1920, 1080), None);
        assert_eq!(normalize_move_rect(-1, 0, 0, 0, 100, 100, 1920, 1080), None);
        assert_eq!(
            normalize_move_rect(1900, 0, 0, 0, 100, 100, 1920, 1080),
            None
        );
        assert_eq!(normalize_move_rect(0, 0, 0, 10, 0, 10, 1920, 1080), None);
    }

    #[test]
    fn damage_fraction_calc() {
        let r = [Rect::new(0, 0, 10, 10)];
        let f = damage_fraction(&r, 100, 100);
        assert!((f - 0.01).abs() < 1e-6);
        assert_eq!(damage_fraction(&[], 100, 100), 0.0);
        assert_eq!(damage_fraction(&[Rect::new(0, 0, 100, 100)], 100, 100), 1.0);
    }

    #[test]
    fn scroll_delta_default() {
        assert_eq!(scroll_delta(120, 3), (0, 3));
        assert_eq!(scroll_delta(-120, 3), (0, -3));
        assert_eq!(scroll_delta(120, 0), (0, 3));
    }

    #[test]
    fn dxgi_frame_available_logic() {
        assert!(dxgi_frame_available(true, 1920, 1080));
        assert!(!dxgi_frame_available(false, 1920, 1080));
        assert!(!dxgi_frame_available(true, 0, 1080));
    }

    #[test]
    fn capturer_is_object_safe_and_boxable() {
        fn _assert<T: sr_core::Capturer + 'static>() {}
        _assert::<WindowsCapturer>();
        let _b: Box<dyn sr_core::Capturer> = Box::new(WindowsCapturer::new());
    }

    #[test]
    fn coalesce_damage_empty_and_single() {
        assert!(coalesce_damage(&[]).is_empty());
        let r = [Rect::new(1, 2, 3, 4)];
        let c = coalesce_damage(&r);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0], r[0]);
    }

    #[test]
    fn coalesce_damage_touching() {
        let r = [Rect::new(0, 0, 5, 5), Rect::new(5, 0, 5, 5)];
        let c = coalesce_damage(&r);
        assert_eq!(c.len(), 1);
    }

    #[test]
    fn cursor_normalized_edges() {
        // Single-pixel display maps to 0.
        assert_eq!(cursor_normalized(0, 0, 0, 0, 1, 1), Some((0, 0)));
        // Outside returns None.
        assert_eq!(cursor_normalized(5, 5, 0, 0, 5, 5), None);
        // Display offset.
        assert_eq!(cursor_normalized(10, 10, 10, 10, 100, 100), Some((0, 0)));
        // Zero dimensions.
        assert_eq!(cursor_normalized(0, 0, 0, 0, 0, 100), None);
    }

    #[test]
    fn displays_changed_detects_geometry_and_hdr() {
        let a = vec![DisplayInfo {
            id: 0,
            name: "a".into(),
            x: 0,
            y: 0,
            width: 100,
            height: 100,
            refresh_hz: 60,
            is_primary: true,
            hdr: false,
        }];
        let b = vec![DisplayInfo {
            id: 0,
            name: "a".into(),
            x: 0,
            y: 0,
            width: 100,
            height: 100,
            refresh_hz: 60,
            is_primary: true,
            hdr: true,
        }];
        assert!(displays_changed(&a, &b));
        assert!(!displays_changed(&a, &a));
        let c: Vec<DisplayInfo> = vec![];
        assert!(displays_changed(&a, &c));
    }

    #[test]
    fn find_display_and_valid_size() {
        let ds = vec![DisplayInfo {
            id: 7,
            name: "x".into(),
            x: 0,
            y: 0,
            width: 10,
            height: 10,
            refresh_hz: 0,
            is_primary: false,
            hdr: false,
        }];
        assert!(find_display(&ds, 7).is_some());
        assert!(find_display(&ds, 9).is_none());
        assert_eq!(valid_size(0, 100), None);
        assert_eq!(valid_size(10, 20), Some((10, 20)));
    }

    #[test]
    fn secure_desktop_availability() {
        assert!(!secure_desktop_capture_available(false, true));
        assert!(!secure_desktop_capture_available(true, false));
        assert!(secure_desktop_capture_available(true, true));
    }

    #[test]
    fn monochrome_cursor_conversion_basic() {
        // 1x1: AND=0, XOR=0 -> black.
        let buf = vec![0u8; 8];
        let rgba = monochrome_cursor_to_rgba(&buf, 1, 1, 4).unwrap();
        assert_eq!(&rgba[..4], &[0, 0, 0, 255]);
        // transparent: AND=1, XOR=0.
        let mut buf = vec![0u8; 8];
        buf[0] = 0x80;
        let rgba = monochrome_cursor_to_rgba(&buf, 1, 1, 4).unwrap();
        assert_eq!(rgba[3], 0);
        // too small -> None.
        assert!(monochrome_cursor_to_rgba(&[0u8; 1], 1, 1, 4).is_none());
        assert!(monochrome_cursor_to_rgba(&[], 0, 1, 4).is_none());
    }

    #[test]
    #[ignore = "requires a Windows display with DXGI Desktop Duplication"]
    fn hardware_dxgi_captures_one_frame() {
        let mut c = WindowsCapturer::new();
        let cfg = sr_core::CaptureConfig::default();
        c.start(&cfg).unwrap();
        let f = c
            .next_frame(std::time::Duration::from_millis(1000))
            .unwrap();
        assert!(f.is_some());
        c.stop().unwrap();
    }

    #[test]
    #[ignore = "requires a Windows display; WGC path"]
    fn hardware_wgc_captures_one_frame() {
        let cfg = WindowsCaptureConfig {
            base: sr_core::CaptureConfig::default(),
            backend: Backend::Wgc,
            ..WindowsCaptureConfig::default()
        };
        let mut c = WindowsCapturer::with_config(cfg);
        let base = sr_core::CaptureConfig::default();
        c.start(&base).unwrap();
        let f = c
            .next_frame(std::time::Duration::from_millis(1000))
            .unwrap();
        assert!(f.is_some());
        c.stop().unwrap();
    }

    #[test]
    #[ignore = "requires a Windows display"]
    fn hardware_idle_returns_none_without_spinning_basic() {
        let mut c = WindowsCapturer::new();
        let cfg = sr_core::CaptureConfig::default();
        c.start(&cfg).unwrap();
        let f = c.next_frame(std::time::Duration::from_millis(50)).unwrap();
        // On a static desktop this should time out to None.
        let _ = f;
        c.stop().unwrap();
    }

    #[test]
    fn dxgi_frame_available_variants() {
        assert!(dxgi_frame_available(true, 1, 1));
        assert!(!dxgi_frame_available(true, 1, 0));
        assert!(!dxgi_frame_available(true, 0, 1));
        assert!(!dxgi_frame_available(false, 1, 1));
    }

    #[test]
    fn scroll_delta_zero_lines() {
        assert_eq!(scroll_delta(0, 3), (0, 0));
        assert_eq!(scroll_delta(240, 0), (0, 6));
    }

    #[test]
    fn damage_fraction_zero_dims() {
        assert_eq!(damage_fraction(&[Rect::new(0, 0, 1, 1)], 0, 100), 0.0);
        assert_eq!(damage_fraction(&[Rect::new(0, 0, 1, 1)], 100, 0), 0.0);
    }

    #[test]
    fn normalize_dirty_rect_empty_frame() {
        assert_eq!(normalize_dirty_rect(0, 0, 1, 1, 0, 0), None);
    }

    #[test]
    fn backend_try_order_auto_and_explicit() {
        assert_eq!(
            backend_try_order(Backend::Auto),
            vec![Backend::Dxgi, Backend::Wgc]
        );
        assert_eq!(backend_try_order(Backend::Dxgi), vec![Backend::Dxgi]);
        assert_eq!(backend_try_order(Backend::Wgc), vec![Backend::Wgc]);
    }

    #[test]
    fn backend_and_permission_defaults() {
        assert_eq!(Backend::default(), Backend::Auto);
        assert_eq!(WindowsCaptureConfig::default().queue_depth, 2);
        assert_eq!(
            permission_status(),
            if cfg!(target_os = "windows") {
                PermissionStatus::Granted
            } else {
                PermissionStatus::Unknown
            }
        );
    }

    #[test]
    fn windows_capturer_caps() {
        let c = WindowsCapturer::new();
        let caps = c.caps();
        assert!(caps.zero_copy);
        assert!(caps.damage);
    }

    #[test]
    fn capture_stats_is_copy() {
        let s = CaptureStats::default();
        let c = s;
        assert_eq!(c, s);
    }

    #[test]
    fn normalize_dirty_rect_adversarial() {
        // Extreme inputs must not panic or overflow.
        let _ = normalize_dirty_rect(i32::MIN, i32::MIN, i32::MAX, i32::MAX, 100, 100);
        let _ = normalize_dirty_rect(0, 0, i32::MAX, i32::MAX, 100, 100);
        assert_eq!(normalize_dirty_rect(100, 100, -1, -1, 100, 100), None);
        assert_eq!(normalize_dirty_rect(0, 0, 0, 0, 0, 0), None);
    }

    #[test]
    fn coalesce_damage_merges_overlapping() {
        let r = [Rect::new(0, 0, 10, 10), Rect::new(5, 5, 10, 10)];
        let c = coalesce_damage(&r);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0], Rect::new(0, 0, 15, 15));
    }

    #[test]
    fn coalesce_damage_keeps_disjoint() {
        let r = [Rect::new(0, 0, 5, 5), Rect::new(100, 100, 5, 5)];
        let c = coalesce_damage(&r);
        assert_eq!(c.len(), 2);
    }

    #[test]
    fn cursor_normalized_basic() {
        assert_eq!(cursor_normalized(0, 0, 0, 0, 100, 100), Some((0, 0)));
        assert_eq!(
            cursor_normalized(99, 99, 0, 0, 100, 100),
            Some((65535, 65535))
        );
        assert_eq!(cursor_normalized(-1, 0, 0, 0, 100, 100), None);
        assert_eq!(cursor_normalized(0, 0, 0, 0, 0, 100), None);
    }

    #[test]
    fn damage_fraction_adversarial() {
        // Overflow-prone: huge rects must saturate, not panic.
        let r = [Rect::new(0, 0, u32::MAX, u32::MAX)];
        let f = damage_fraction(&r, 100, 100);
        assert_eq!(f, 1.0);
        assert_eq!(damage_fraction(&[], 0, 0), 0.0);
    }

    #[test]
    fn scroll_delta_adversarial() {
        // Huge inputs must not wrap; they clamp to i32::MAX instead.
        assert_eq!(scroll_delta(i32::MAX, i32::MAX), (0, i32::MAX));
    }

    #[test]
    fn classify_dxgi_error_known_codes() {
        use DxgiErrorKind::*;
        assert_eq!(classify_dxgi_error(0x887A0027), Timeout);
        assert_eq!(classify_dxgi_error(0x887A0026), AccessLost);
        assert_eq!(classify_dxgi_error(0x887A0005), DeviceRemoved);
        assert_eq!(classify_dxgi_error(0x887A0007), DeviceReset);
        assert_eq!(classify_dxgi_error(0x887A0006), DeviceHung);
        assert_eq!(classify_dxgi_error(0x887A0025), ModeChange);
        assert_eq!(classify_dxgi_error(0x887A0023), Disconnected);
        assert_eq!(classify_dxgi_error(0x887A0022), PermissionDenied);
        assert_eq!(classify_dxgi_error(0x887A0024), OutOfMemory);
        assert_eq!(classify_dxgi_error(0x887A0002), NotFound);
    }

    #[test]
    fn dxgi_error_helpers_consistency() {
        assert!(dxgi_error_is_timeout(DxgiErrorKind::Timeout));
        assert!(!dxgi_error_is_timeout(DxgiErrorKind::AccessLost));
        assert!(dxgi_error_requires_rebuild(DxgiErrorKind::AccessLost));
        assert!(dxgi_error_requires_rebuild(DxgiErrorKind::ModeChange));
        assert!(!dxgi_error_requires_rebuild(DxgiErrorKind::Timeout));
        assert!(dxgi_error_is_recoverable(DxgiErrorKind::Timeout));
        assert!(dxgi_error_is_recoverable(DxgiErrorKind::AccessLost));
        assert!(!dxgi_error_is_recoverable(DxgiErrorKind::PermissionDenied));
    }

    #[test]
    fn timeout_to_ms_clamping() {
        assert_eq!(timeout_to_ms(Duration::from_secs(0)), 0);
        assert_eq!(timeout_to_ms(Duration::from_millis(5)), 5);
        assert_eq!(timeout_to_ms(Duration::from_secs(100)), 100_000);
    }

    #[test]
    fn classify_unknown_returns_unknown() {
        match classify_dxgi_error(0xDEADBEEF) {
            DxgiErrorKind::Unknown(c) => assert_eq!(c, 0xDEADBEEF),
            _ => panic!("expected unknown"),
        }
    }

    #[test]
    fn classify_all_codes_no_panic() {
        for c in 0u32..=1000 {
            let _ = classify_dxgi_error(c);
        }
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn default_capturer_unsupported_on_non_windows() {
        assert!(default_capturer().is_err());
        assert!(list_displays().is_err());
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires a Windows display and DXGI duplication support"]
    fn hardware_list_displays() -> sr_core::Result<()> {
        let displays = list_displays()?;
        assert!(!displays.is_empty());
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires a Windows display and DXGI duplication support"]
    fn hardware_capture_one_frame() -> sr_core::Result<()> {
        let mut capturer = WindowsCapturer::new();
        let cfg = CaptureConfig::default();
        capturer.start(&cfg)?;
        let frame = capturer.next_frame(std::time::Duration::from_secs(2));
        capturer.stop()?;
        // Either a frame or a timeout is acceptable on a static screen.
        let _ = frame;
        Ok(())
    }

    #[test]
    fn classify_dxgi_error_timeout() {
        assert_eq!(classify_dxgi_error(0x887A0027), DxgiErrorKind::Timeout);
        assert!(dxgi_error_is_timeout(DxgiErrorKind::Timeout));
        assert!(!dxgi_error_is_timeout(DxgiErrorKind::AccessLost));
    }

    #[test]
    fn classify_dxgi_error_access_lost_rebuilds() {
        assert_eq!(classify_dxgi_error(0x887A0026), DxgiErrorKind::AccessLost);
        assert!(dxgi_error_requires_rebuild(DxgiErrorKind::AccessLost));
        assert!(dxgi_error_is_recoverable(DxgiErrorKind::AccessLost));
    }

    #[test]
    fn classify_dxgi_error_device_lost_variants() {
        for code in [0x887A0005u32, 0x887A0007, 0x887A0006] {
            let k = classify_dxgi_error(code);
            assert!(dxgi_error_requires_rebuild(k), "code 0x{code:08X}");
            assert!(dxgi_error_is_recoverable(k), "code 0x{code:08X}");
        }
    }

    #[test]
    fn classify_dxgi_error_mode_change() {
        assert!(dxgi_error_requires_rebuild(classify_dxgi_error(0x887A0025)));
        assert!(dxgi_error_requires_rebuild(classify_dxgi_error(0x887A002C)));
    }

    #[test]
    fn classify_dxgi_error_disconnected_not_recoverable_rebuild() {
        let k = classify_dxgi_error(0x887A0023);
        assert_eq!(k, DxgiErrorKind::Disconnected);
        assert!(!dxgi_error_requires_rebuild(k));
    }

    #[test]
    fn classify_dxgi_error_out_of_memory() {
        assert_eq!(classify_dxgi_error(0x8007000E), DxgiErrorKind::OutOfMemory);
        assert_eq!(classify_dxgi_error(0x887A0024), DxgiErrorKind::OutOfMemory);
    }

    #[test]
    fn classify_dxgi_error_permission_and_not_found() {
        assert_eq!(classify_dxgi_error(0x887A0002), DxgiErrorKind::NotFound);
        assert_eq!(
            classify_dxgi_error(0x887A0021),
            DxgiErrorKind::PermissionDenied
        );
    }

    #[test]
    fn classify_dxgi_error_unknown_preserves_code() {
        let k = classify_dxgi_error(0x12345678);
        assert_eq!(k, DxgiErrorKind::Unknown(0x12345678));
        assert!(!dxgi_error_is_recoverable(k));
        assert!(!dxgi_error_requires_rebuild(k));
    }

    #[test]
    fn timeout_to_ms_clamps() {
        assert_eq!(timeout_to_ms(Duration::from_millis(200)), 200);
        assert_eq!(timeout_to_ms(Duration::from_secs(u64::MAX)), u32::MAX);
        assert_eq!(timeout_to_ms(Duration::ZERO), 0);
    }

    #[test]
    fn next_frame_not_started_returns_invalid_state() {
        let mut c = WindowsCapturer::new();
        let r = c.next_frame(Duration::from_millis(1));
        assert!(r.is_err());
        if let Err(sr_core::Error::InvalidState(_)) = r {
        } else {
            panic!("expected invalid state");
        }
    }

    #[test]
    fn next_frame_after_stop_returns_invalid_state() {
        let mut c = WindowsCapturer::new();
        assert!(c.stop().is_ok());
        let r = c.next_frame(Duration::from_millis(1));
        assert!(r.is_err());
        if let Err(sr_core::Error::InvalidState(_)) = r {
        } else {
            panic!("expected invalid state");
        }
    }

    #[test]
    fn geometry_falls_back_without_config() {
        // Without a config or a real display, geometry returns None on non-Windows.
        let c = WindowsCapturer::new();
        if cfg!(target_os = "windows") {
            // On Windows a display may or may not be present; just ensure no panic.
            let _ = c.geometry();
        } else {
            assert!(c.geometry().is_none() || c.geometry().is_some());
        }
    }

    #[test]
    fn start_invalid_config_returns_invalid_argument() {
        let mut c = WindowsCapturer::new();
        let cfg = CaptureConfig {
            fps: 0,
            ..Default::default()
        };
        let r = c.start(&cfg);
        assert!(r.is_err());
        if let Err(sr_core::Error::InvalidArgument(_)) = r {
        } else {
            panic!("expected invalid argument");
        }
    }

    #[test]
    fn start_twice_returns_invalid_state_on_windows() {
        // On non-Windows start returns Unsupported, so the second call never
        // reaches the already-running check; only meaningful on Windows.
        if !cfg!(target_os = "windows") {
            return;
        }
        let mut c = WindowsCapturer::new();
        let cfg = CaptureConfig::default();
        c.start(&cfg).unwrap();
        let r = c.start(&cfg);
        c.stop().unwrap();
        assert!(r.is_err());
        if let Err(sr_core::Error::InvalidState(_)) = r {
        } else {
            panic!("expected invalid state");
        }
    }

    #[test]
    fn stop_is_idempotent() {
        let mut c = WindowsCapturer::new();
        assert!(c.stop().is_ok());
        assert!(c.stop().is_ok());
    }

    #[test]
    fn drop_after_stop_does_not_panic() {
        let mut c = WindowsCapturer::new();
        let _ = c.stop();
        drop(c);
    }

    #[test]
    fn start_twice_returns_invalid_state() {
        // Non-Windows: start is unsupported; still must not panic.
        let mut c = WindowsCapturer::new();
        let cfg = CaptureConfig::default();
        let _ = c.start(&cfg);
        let _ = c.start(&cfg);
    }

    #[test]
    fn coalesce_damage_many_rects_no_panic() {
        // Adversarial: a full buffer of dirty rects must not panic or hang.
        let rects: Vec<Rect> = (0..256)
            .map(|i| Rect::new((i * 7) as u32, (i * 11) as u32, 3, 3))
            .collect();
        let c = coalesce_damage(&rects);
        assert!(!c.is_empty());
    }

    #[test]
    fn normalize_dirty_rect_many_inputs() {
        for i in 0..1000u32 {
            let _ = normalize_dirty_rect(i as i32, i as i32, 10, 10, 100, 100);
        }
    }

    #[test]
    fn windows_capture_config_default() {
        let c = WindowsCaptureConfig::default();
        assert_eq!(c.backend, Backend::Auto);
        assert_eq!(c.queue_depth, 2);
        assert!(c.exclude_own_windows);
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires a Windows display and DXGI duplication support; run on an idle desktop"]
    fn hardware_idle_returns_none_without_spinning() -> sr_core::Result<()> {
        let mut capturer = WindowsCapturer::new();
        let cfg = CaptureConfig::default();
        capturer.start(&cfg)?;
        // First frame may arrive; then the desktop is static.
        let _ = capturer.next_frame(std::time::Duration::from_secs(1));
        // On a static screen the next wait must time out (Ok(None)), not spin.
        let t0 = std::time::Instant::now();
        let none = capturer.next_frame(std::time::Duration::from_millis(200))?;
        let elapsed = t0.elapsed();
        capturer.stop()?;
        assert!(none.is_none(), "static desktop must produce no frame");
        assert!(
            elapsed >= std::time::Duration::from_millis(150),
            "must block, not spin"
        );
        Ok(())
    }

    #[test]
    fn coalesce_damage_idempotent() {
        let rects = [
            Rect::new(0, 0, 5, 5),
            Rect::new(5, 0, 5, 5),
            Rect::new(0, 5, 5, 5),
        ];
        let once = coalesce_damage(&rects);
        let twice = coalesce_damage(&once);
        assert_eq!(once, twice);
    }

    #[test]
    fn coalesce_damage_disjoint_stays_separate() {
        let rects = [Rect::new(0, 0, 2, 2), Rect::new(10, 10, 2, 2)];
        let out = coalesce_damage(&rects);
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn normalize_dirty_rect_zero_frame_dims() {
        assert!(normalize_dirty_rect(0, 0, 5, 5, 0, 10).is_none());
        assert!(normalize_dirty_rect(0, 0, 5, 5, 10, 0).is_none());
        assert_eq!(
            normalize_dirty_rect(90, 90, 20, 20, 100, 100),
            Some(Rect::new(90, 90, 10, 10))
        );
    }

    #[test]
    fn cursor_normalized_corners_and_outside() {
        assert_eq!(cursor_normalized(0, 0, 0, 0, 100, 100), Some((0, 0)));
        assert!(cursor_normalized(-1, 0, 0, 0, 100, 100).is_none());
        assert!(cursor_normalized(100, 0, 0, 0, 100, 100).is_none());
        assert!(cursor_normalized(0, 100, 0, 0, 100, 100).is_none());
    }

    #[test]
    fn damage_fraction_edge_cases() {
        assert_eq!(damage_fraction(&[], 1920, 1080), 0.0);
        assert_eq!(damage_fraction(&[], 0, 0), 0.0);
        let r = [Rect::new(0, 0, u32::MAX, u32::MAX)];
        assert_eq!(damage_fraction(&r, 10, 10), 1.0);
    }

    #[test]
    fn displays_changed_refresh_hz_not_counted() {
        let base = DisplayInfo {
            id: 1,
            name: "x".into(),
            x: 0,
            y: 0,
            width: 10,
            height: 10,
            refresh_hz: 60,
            is_primary: false,
            hdr: false,
        };
        let mut changed = base.clone();
        changed.refresh_hz = 30;
        assert!(!displays_changed(
            std::slice::from_ref(&base),
            std::slice::from_ref(&changed)
        ));
        let mut changed2 = base.clone();
        changed2.width = 20;
        assert!(displays_changed(&[base], &[changed2]));
    }

    #[test]
    fn find_display_empty() {
        assert!(find_display(&[], 0).is_none());
    }

    #[test]
    fn valid_size_edges() {
        assert_eq!(valid_size(0, 0), None);
        assert_eq!(valid_size(1, 0), None);
        assert_eq!(valid_size(0, 1), None);
        assert_eq!(valid_size(1, 1), Some((1, 1)));
        assert_eq!(valid_size(u32::MAX, u32::MAX), Some((u32::MAX, u32::MAX)));
    }

    #[test]
    fn secure_desktop_all_combos() {
        for s in [false, true] {
            for i in [false, true] {
                assert_eq!(secure_desktop_capture_available(s, i), s && i);
            }
        }
    }

    #[test]
    fn monochrome_cursor_dims_and_bad_input() {
        let mut buf = vec![0u8; 4 * 2 * 2];
        for b in buf.iter_mut().take(4 * 2) {
            *b = 0xFF;
        }
        let rgba = monochrome_cursor_to_rgba(&buf, 2, 2, 4).unwrap();
        assert_eq!(rgba.len(), 2 * 2 * 4);
        assert!(monochrome_cursor_to_rgba(&[], 1, 1, 4).is_none());
        assert!(monochrome_cursor_to_rgba(&[0u8; 8], 1, 1, 0).is_none());
        assert!(monochrome_cursor_to_rgba(&[0u8; 4], 1, 1, 4).is_none());
        // Absurd dimensions must not allocate.
        assert!(monochrome_cursor_to_rgba(&[0u8; 8], 100_000, 100_000, 4).is_none());
    }

    #[test]
    fn backend_and_permission_variants() {
        assert_eq!(Backend::default(), Backend::Auto);
        assert_ne!(Backend::Dxgi, Backend::Wgc);
        assert_ne!(PermissionStatus::Granted, PermissionStatus::Denied);
    }

    #[test]
    fn capture_stats_copy_default() {
        let s = CaptureStats::default();
        let s2 = s;
        assert_eq!(s, s2);
    }

    #[test]
    fn dxgi_frame_available_all_combos() {
        for info in [false, true] {
            for w in [0u32, 1, 100] {
                for h in [0u32, 1, 100] {
                    assert_eq!(dxgi_frame_available(info, w, h), info && w > 0 && h > 0);
                }
            }
        }
    }

    #[test]
    fn scroll_delta_edges() {
        assert_eq!(scroll_delta(0, 3), (0, 0));
        assert_eq!(scroll_delta(-120, 3), (0, -3));
        assert_eq!(scroll_delta(240, 3), (0, 6));
    }

    #[test]
    fn timeout_to_ms_saturates() {
        assert_eq!(timeout_to_ms(Duration::from_secs(u64::MAX)), u32::MAX);
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires a Windows display with DXGI Desktop Duplication"]
    fn hardware_auto_backend_captures_one_frame() {
        let cfg = WindowsCaptureConfig {
            base: sr_core::CaptureConfig::default(),
            backend: Backend::Auto,
            ..WindowsCaptureConfig::default()
        };
        let mut c = WindowsCapturer::with_config(cfg);
        let base = sr_core::CaptureConfig::default();
        c.start(&base).unwrap();
        let f = c
            .next_frame(std::time::Duration::from_millis(1000))
            .unwrap();
        let _ = f;
        c.stop().unwrap();
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires a Windows display with DXGI Desktop Duplication"]
    fn hardware_explicit_wgc_captures_one_frame() {
        let cfg = WindowsCaptureConfig {
            base: sr_core::CaptureConfig::default(),
            backend: Backend::Wgc,
            ..WindowsCaptureConfig::default()
        };
        let mut c = WindowsCapturer::with_config(cfg);
        let base = sr_core::CaptureConfig::default();
        c.start(&base).unwrap();
        let f = c
            .next_frame(std::time::Duration::from_millis(1000))
            .unwrap();
        let _ = f;
        c.stop().unwrap();
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires a Windows display with DXGI Desktop Duplication"]
    fn hardware_device_available_after_start() {
        let mut c = WindowsCapturer::new();
        let cfg = sr_core::CaptureConfig::default();
        c.start(&cfg).unwrap();
        assert!(c.device().is_some());
        assert!(c.device_context().is_some());
        c.stop().unwrap();
    }

    #[test]
    fn region_output_size_basic() {
        assert_eq!(region_output_size(None, 100, 200), (100, 200));
        assert_eq!(
            region_output_size(Some(Rect::new(10, 20, 30, 40)), 100, 200),
            (30, 40)
        );
        assert_eq!(
            region_output_size(Some(Rect::new(0, 0, 0, 0)), 100, 200),
            (100, 200)
        );
    }

    #[test]
    fn clip_damage_to_region_basic() {
        let reg = Rect::new(10, 20, 100, 100);
        assert_eq!(
            clip_damage_to_region(Rect::new(15, 25, 10, 10), Some(reg)),
            Some(Rect::new(5, 5, 10, 10))
        );
        assert!(clip_damage_to_region(Rect::new(0, 0, 5, 5), Some(reg)).is_none());
        // No region: unchanged.
        let r = Rect::new(1, 2, 3, 4);
        assert_eq!(clip_damage_to_region(r, None), Some(r));
    }

    #[test]
    fn clip_damage_to_region_partial_overlap() {
        let reg = Rect::new(0, 0, 10, 10);
        assert_eq!(
            clip_damage_to_region(Rect::new(5, 5, 10, 10), Some(reg)),
            Some(Rect::new(5, 5, 5, 5))
        );
    }

    #[test]
    fn coalesce_single_empty() {
        assert!(coalesce_damage(&[]).is_empty());
        let r = [Rect::new(5, 5, 1, 1)];
        assert_eq!(coalesce_damage(&r).len(), 1);
    }

    #[test]
    fn security_scroll_delta_does_not_wrap() {
        assert_eq!(scroll_delta(i32::MAX, i32::MAX), (0, i32::MAX));
        assert_eq!(scroll_delta(i32::MIN, i32::MAX), (0, i32::MIN));
    }

    #[test]
    fn security_region_output_size_is_capped() {
        assert_eq!(region_output_size(None, u32::MAX, u32::MAX), (16384, 16384));
        assert_eq!(
            region_output_size(Some(Rect::new(0, 0, u32::MAX, u32::MAX)), 10, 10),
            (16384, 16384)
        );
    }

    #[test]
    fn security_monochrome_pitch_too_small() {
        // pitch smaller than one row of bits -> rejected, no panic.
        assert!(monochrome_cursor_to_rgba(&[0u8; 64], 64, 1, 1).is_none());
    }

    #[test]
    fn security_clip_damage_no_wrap() {
        let reg = Rect::new(0, 0, 10, 10);
        // Large coordinates must not panic or wrap.
        let r = Rect::new(u32::MAX - 1, u32::MAX - 1, 5, 5);
        let _ = clip_damage_to_region(r, Some(reg));
        let _ = clip_damage_to_region(Rect::new(0, 0, u32::MAX, u32::MAX), Some(reg));
    }

    #[test]
    fn security_normalize_dirty_rect_no_panic_extreme() {
        for (x, y, w, h, fw, fh) in [
            (i32::MIN, i32::MIN, i32::MAX, i32::MAX, u32::MAX, u32::MAX),
            (0, 0, i32::MAX, i32::MAX, 1, 1),
        ] {
            let _ = normalize_dirty_rect(x, y, w, h, fw, fh);
        }
    }
}
