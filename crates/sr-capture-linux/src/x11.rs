//! X11 capture backend (XDamage + GetImage).

use std::os::unix::io::AsRawFd;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sr_core::{
    CaptureCaps, CaptureConfig, CapturedFrame, CursorMode, CursorUpdate, Error, NativeSurface,
    PixelFormat, Rect, Resolution, Result,
};
use x11rb::connection::Connection;
use x11rb::protocol::damage::{self as xdamage, ReportLevel};
use x11rb::protocol::xproto;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

use crate::backend::Backend;
use crate::cursor::normalize as normalize_cursor;
use crate::damage;

use crate::{MAX_DIM, MAX_FRAME_BYTES};
const MAX_DAMAGE_RECTS: usize = 4096;

struct ShmSegment {
    shmaddr: usize,
    shm_size: usize,
    shmid: i32,
}

impl AsRef<[u8]> for ShmSegment {
    fn as_ref(&self) -> &[u8] {
        // SAFETY: `shmaddr` points to a mapped SysV segment of at least
        // `shm_size` bytes for the lifetime of this value.
        unsafe { std::slice::from_raw_parts(self.shmaddr as *const u8, self.shm_size) }
    }
}

impl Drop for ShmSegment {
    fn drop(&mut self) {
        if self.shmaddr != 0 {
            // SAFETY: detach a previously attached SysV shared memory segment.
            unsafe { libc::shmdt(self.shmaddr as *const _) };
        }
        if self.shmid >= 0 {
            // SAFETY: remove a SysV shared memory segment we created.
            unsafe { libc::shmctl(self.shmid, libc::IPC_RMID, std::ptr::null_mut()) };
        }
    }
}

// SAFETY: the segment owns its mapping and is not tied to a thread.
unsafe impl Send for ShmSegment {}

/// X11 capture backend (XDamage + GetImage/XShm).
///
/// # Examples
///
/// ```ignore
/// use sr_capture_linux::x11::X11Backend;
/// let b = X11Backend::new();
/// ```
pub struct X11Backend {
    conn: Option<RustConnection>,
    screen_num: usize,
    root: u32,
    damage_id: u32,
    width: u32,  // full screen width
    height: u32, // full screen height
    capture_x: i16,
    capture_y: i16,
    capture_w: u16,
    capture_h: u16,
    cursor_mode: CursorMode,
    display_id: u32,
    last_cursor_serial: u32,
    damage_rects: Vec<Rect>,
    damage_scratch: Vec<Rect>,
    started: bool,
    first_frame: bool,
}

impl Default for X11Backend {
    fn default() -> Self {
        Self::new()
    }
}

impl X11Backend {
    /// Create a new X11 backend.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// use sr_capture_linux::x11::X11Backend;
    /// let b = X11Backend::new();
    /// ```
    pub fn new() -> Self {
        X11Backend {
            conn: None,
            screen_num: 0,
            root: 0,
            damage_id: 0,
            width: 0,
            height: 0,
            capture_x: 0,
            capture_y: 0,
            capture_w: 0,
            capture_h: 0,
            cursor_mode: CursorMode::Separate,
            display_id: 0,
            last_cursor_serial: 0,
            damage_rects: Vec::with_capacity(64),
            damage_scratch: Vec::with_capacity(64),
            started: false,
            first_frame: false,
        }
    }
}

impl X11Backend {
    fn capture_getimage(&self, conn: &RustConnection, needed: usize) -> Result<bytes::Bytes> {
        let reply = xproto::get_image(
            conn,
            xproto::ImageFormat::Z_PIXMAP,
            self.root,
            self.capture_x,
            self.capture_y,
            self.capture_w,
            self.capture_h,
            !0,
        )
        .map_err(|e| {
            let s = e.to_string();
            let low = s.to_lowercase();
            if low.contains("closed")
                || low.contains("broken pipe")
                || low.contains("connection reset")
                || low.contains("not connected")
            {
                Error::closed(format!("get_image: {s}"))
            } else {
                Error::platform(format!("get_image: {s}"))
            }
        })?
        .reply()
        .map_err(|e| {
            let s = e.to_string();
            let low = s.to_lowercase();
            if low.contains("closed")
                || low.contains("broken pipe")
                || low.contains("connection reset")
                || low.contains("not connected")
            {
                Error::closed(format!("get_image reply: {s}"))
            } else {
                Error::platform(format!("get_image reply: {s}"))
            }
        })?;
        let mut buf = Vec::with_capacity(needed);
        let n = reply.data.len().min(needed);
        // Copy first, then zero-fill only the tail to avoid touching every byte twice.
        buf.extend_from_slice(&reply.data[..n]);
        if buf.len() < needed {
            buf.resize(needed, 0);
        }
        Ok(bytes::Bytes::from(buf))
    }

    fn try_capture_shm(&self, conn: &RustConnection, needed: usize) -> Result<bytes::Bytes> {
        let size = needed + 64;
        // SAFETY: libc FFI call. IPC_PRIVATE creates a new segment; mode 0o600
        // restricts access to the current user.
        let shmid = unsafe { libc::shmget(libc::IPC_PRIVATE, size, libc::IPC_CREAT | 0o600) };
        if shmid < 0 {
            let e = std::io::Error::last_os_error();
            return Err(Error::platform(format!("shmget failed: {e}")));
        }
        // SAFETY: libc FFI call. A successful shmat returns a mapped address;
        // (void *)-1 indicates failure and is handled below.
        let addr = unsafe { libc::shmat(shmid, std::ptr::null(), 0) } as usize;
        if addr == usize::MAX {
            // SAFETY: remove a SysV shared memory segment we created.
            unsafe { libc::shmctl(shmid, libc::IPC_RMID, std::ptr::null_mut()) };
            let e = std::io::Error::last_os_error();
            return Err(Error::platform(format!("shmat failed: {e}")));
        }
        let segment = ShmSegment {
            shmaddr: addr,
            shm_size: size,
            shmid,
        };

        let shmseg = match conn.generate_id() {
            Ok(id) => id,
            Err(_) => return Err(Error::platform("generate shm seg id failed")),
        };
        let attached = conn.flush().is_ok()
            && x11rb::protocol::shm::attach(conn, shmseg, segment.shmid as u32, false)
                .map(|c| c.check().is_ok())
                .unwrap_or(false);
        if !attached {
            let _ = x11rb::protocol::shm::detach(conn, shmseg);
            return Err(Error::platform("shm attach failed"));
        }

        let res = x11rb::protocol::shm::get_image(
            conn,
            self.root,
            self.capture_x,
            self.capture_y,
            self.capture_w,
            self.capture_h,
            !0,
            2, // ZPixmap
            shmseg,
            0,
        )
        .map_err(|e| Error::platform(format!("shm get_image: {e}")))
        .and_then(|c| {
            c.reply()
                .map_err(|e| Error::platform(format!("shm reply: {e}")))
        });

        let _ = x11rb::protocol::shm::detach(conn, shmseg);
        let _ = conn.flush();

        match res {
            Ok(_) if segment.shm_size >= needed => {
                Ok(bytes::Bytes::from_owner(segment).slice(0..needed))
            }
            Ok(_) => Err(Error::platform("shm segment too small")),
            Err(e) => Err(e),
        }
    }
}

impl Backend for X11Backend {
    fn kind(&self) -> crate::backend::BackendKind {
        crate::backend::BackendKind::X11
    }
    fn name(&self) -> &'static str {
        "x11"
    }
    fn caps(&self) -> CaptureCaps {
        CaptureCaps {
            backend: "x11",
            max_width: 0,
            max_height: 0,
            formats: vec![PixelFormat::Bgra8],
            zero_copy: false,
            damage: true,
            cursor: true,
            audio: false,
        }
    }

    fn start(&mut self, config: &CaptureConfig) -> Result<()> {
        if self.started {
            return Err(Error::invalid_state("already started"));
        }
        config.validate()?;
        let (conn, screen_num) =
            x11rb::connect(None).map_err(|e| Error::platform(format!("x11 connect: {e}")))?;
        let setup = conn.setup();
        if screen_num >= setup.roots.len() {
            return Err(Error::platform("invalid screen index"));
        }
        let screen = &setup.roots[screen_num];
        let root = screen.root;
        let screen_w = screen.width_in_pixels as u32;
        let screen_h = screen.height_in_pixels as u32;
        if screen_w == 0 || screen_h == 0 || screen_w > MAX_DIM || screen_h > MAX_DIM {
            return Err(Error::platform("invalid screen dimensions"));
        }
        let requested_display = config.display_id.unwrap_or(0);
        let (base_x, base_y, base_w, base_h) = selected_display_geometry(
            &conn,
            root,
            requested_display,
        )
        .unwrap_or((0, 0, screen_w as u16, screen_h as u16));

        // Damage extension.
        xdamage::query_version(&conn, 1, 1)
            .map_err(|e| Error::platform(format!("damage query: {e}")))?
            .reply()
            .map_err(|e| Error::platform(format!("damage reply: {e}")))?;

        let damage_id = conn
            .generate_id()
            .map_err(|e| Error::platform(format!("generate id: {e}")))?;
        xdamage::create(&conn, damage_id, root, ReportLevel::RAW_RECTANGLES)
            .map_err(|e| Error::platform(format!("damage create: {e}")))?;
        conn.flush()
            .map_err(|e| Error::platform(format!("flush: {e}")))?;

        // Capture region.
        let (cx, cy, cw, ch) = if let Some(region) = config.region {
            if region.width > MAX_DIM
                || region.height > MAX_DIM
                || region.x > base_w as u32
                || region.y > base_h as u32
                || (region.width != 0 && region.x.saturating_add(region.width) > base_w as u32)
                || (region.height != 0 && region.y.saturating_add(region.height) > base_h as u32)
            {
                return Err(Error::invalid_argument("capture region out of bounds"));
            }
            (
                base_x as i16 + region.x as i16,
                base_y as i16 + region.y as i16,
                if region.width == 0 {
                    base_w
                } else {
                    region.width as u16
                },
                if region.height == 0 {
                    base_h
                } else {
                    region.height as u16
                },
            )
        } else {
            (base_x as i16, base_y as i16, base_w, base_h)
        };
        let (cw, ch) = if config.width != 0 && config.height != 0 {
            // capturers don't scale; keep screen/region size but honour non-zero config only if region absent
            if config.region.is_some() {
                (cw, ch)
            } else {
                // Use screen size regardless; config size is a hint for downstream.
                (screen_w as u16, screen_h as u16)
            }
        } else {
            (cw, ch)
        };

        // Try to set up XShm for faster capture; fall back to GetImage on failure.
        let cw_final = if cw == 0 { screen_w as u16 } else { cw };
        let ch_final = if ch == 0 { screen_h as u16 } else { ch };
        if cw_final == 0 || ch_final == 0 || cw_final as u32 > MAX_DIM || ch_final as u32 > MAX_DIM
        {
            return Err(Error::invalid_argument("capture size out of bounds"));
        }
        let needed = (cw_final as usize)
            .checked_mul(ch_final as usize)
            .and_then(|p| p.checked_mul(4))
            .ok_or_else(|| Error::invalid_argument("capture size overflow"))?;
        if needed > MAX_FRAME_BYTES {
            return Err(Error::invalid_argument("capture frame too large"));
        }
        self.conn = Some(conn);
        self.screen_num = screen_num;
        self.root = root;
        self.damage_id = damage_id;
        self.width = screen_w;
        self.height = screen_h;
        self.capture_x = cx;
        self.capture_y = cy;
        self.capture_w = if cw == 0 { screen_w as u16 } else { cw };
        self.capture_h = if ch == 0 { screen_h as u16 } else { ch };
        self.cursor_mode = config.cursor;
        self.display_id = config.display_id.unwrap_or(0);
        self.started = true;
        self.first_frame = true;
        Ok(())
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<CapturedFrame>> {
        if !self.started {
            return Err(Error::invalid_state("not started"));
        }
        let mut damage_rects = std::mem::take(&mut self.damage_rects);
        let first_frame = self.first_frame;
        let conn = match self.conn.take() {
            Some(c) => c,
            None => {
                self.damage_rects = damage_rects;
                return Err(Error::invalid_state("connection not available"));
            }
        };
        let result: Result<Option<CapturedFrame>> = (|| {
            // Collect damage rectangles.
            let mut damage_overflow = false;
            loop {
                match conn.poll_for_event() {
                    Ok(Some(Event::DamageNotify(dn))) => {
                        if damage_rects.len() < MAX_DAMAGE_RECTS {
                            damage_rects.push(Rect::new(
                                dn.area.x as u32,
                                dn.area.y as u32,
                                dn.area.width as u32,
                                dn.area.height as u32,
                            ));
                        } else {
                            damage_overflow = true;
                        }
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(e) => {
                        let s = e.to_string();
                        let low = s.to_lowercase();
                        if low.contains("closed")
                            || low.contains("broken pipe")
                            || low.contains("connection reset")
                            || low.contains("not connected")
                        {
                            return Err(Error::closed(format!("poll event: {s}")));
                        }
                        return Err(Error::platform(format!("poll event: {s}")));
                    }
                }
            }

            if damage_rects.is_empty() && !self.first_frame {
                // Wait for the socket to become readable (or timeout).
                let fd = conn.stream().as_raw_fd();
                let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
                let mut pfd = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: libc::poll is called with a valid pollfd and count 1.
                loop {
                    let rc = unsafe { libc::poll(&mut pfd, 1, ms) };
                    if rc >= 0 {
                        break;
                    }
                    let e = std::io::Error::last_os_error();
                    if e.raw_os_error() == Some(libc::EINTR) {
                        continue;
                    }
                    return Err(Error::platform(format!("poll: {e}")));
                }
                if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                    return Err(Error::closed("x11 connection lost"));
                }
                loop {
                    match conn.poll_for_event() {
                        Ok(Some(Event::DamageNotify(dn))) => {
                            if damage_rects.len() < MAX_DAMAGE_RECTS {
                                damage_rects.push(Rect::new(
                                    dn.area.x as u32,
                                    dn.area.y as u32,
                                    dn.area.width as u32,
                                    dn.area.height as u32,
                                ));
                            } else {
                                damage_overflow = true;
                            }
                        }
                        Ok(Some(_)) => {}
                        Ok(None) => break,
                        Err(e) => {
                            let s = e.to_string();
                            let low = s.to_lowercase();
                            if low.contains("closed")
                                || low.contains("broken pipe")
                                || low.contains("connection reset")
                                || low.contains("not connected")
                            {
                                return Err(Error::closed(format!("poll event: {s}")));
                            }
                            return Err(Error::platform(format!("poll event: {s}")));
                        }
                    }
                }
            }

            if damage_overflow {
                damage_rects.clear();
            }
            if damage_rects.is_empty() && !first_frame && !damage_overflow {
                return Ok(None);
            }

            let cw = self.capture_w as usize;
            let ch = self.capture_h as usize;
            let needed = cw * ch * 4;
            // Capture pixels, preferring a frame-scoped XShm segment (zero copy) and
            // falling back to GetImage when XShm is unavailable or fails.
            let frame_bytes: bytes::Bytes = match self.try_capture_shm(&conn, needed) {
                Ok(b) => b,
                Err(_) => self.capture_getimage(&conn, needed)?,
            };

            use smallvec::SmallVec;
            let plane = sr_core::Plane::new(frame_bytes, cw * 4);
            let mut planes: SmallVec<[sr_core::Plane; 2]> = SmallVec::new();
            planes.push(plane);
            let cpu = sr_core::CpuFrame {
                width: self.capture_w as u32,
                height: self.capture_h as u32,
                format: PixelFormat::Bgra8,
                planes,
            };
            let surface = NativeSurface::Cpu(cpu);

            // Damage list (local coords).
            let mut damage: SmallVec<[Rect; 4]> = SmallVec::new();
            if !self.first_frame {
                let bounds = Rect::new(
                    self.capture_x as u32,
                    self.capture_y as u32,
                    self.capture_w as u32,
                    self.capture_h as u32,
                );
                damage::sanitize_into(&damage_rects, &bounds, &mut self.damage_scratch);
                damage::coalesce_inplace(&mut self.damage_scratch);
                damage.extend(self.damage_scratch.iter().copied());
            }

            self.first_frame = false;

            // Cursor.
            let cursor = if self.cursor_mode == CursorMode::Separate {
                let pos = xproto::query_pointer(&conn, self.root)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .map(|p| {
                        let (x, y) = normalize_cursor(
                            p.root_x as i32,
                            p.root_y as i32,
                            self.width,
                            self.height,
                        );
                        (x, y)
                    });
                pos.map(|(x, y)| {
                    // Fetch cursor image if the serial changed.
                    let mut shape = None;
                    if let Ok(cookie) = x11rb::protocol::xfixes::get_cursor_image(&conn) {
                        if let Ok(img) = cookie.reply() {
                            if img.cursor_serial != self.last_cursor_serial
                                && img.width > 0
                                && img.height > 0
                                && (img.width as u64 * img.height as u64)
                                    <= (MAX_FRAME_BYTES as u64 / 4)
                            {
                                self.last_cursor_serial = img.cursor_serial;
                                let total = img.width as usize * img.height as usize * 4;
                                let mut rgba = Vec::new();
                                if rgba.try_reserve_exact(total).is_ok() {
                                    for px in &img.cursor_image {
                                        let a = ((px >> 24) & 0xff) as u8;
                                        let r = ((px >> 16) & 0xff) as u8;
                                        let g = ((px >> 8) & 0xff) as u8;
                                        let b = (px & 0xff) as u8;
                                        rgba.extend_from_slice(&[r, g, b, a]);
                                    }
                                    shape = Some(sr_core::CursorShape {
                                        width: img.width,
                                        height: img.height,
                                        hotspot_x: img.xhot,
                                        hotspot_y: img.yhot,
                                        rgba: bytes::Bytes::from(rgba),
                                    });
                                }
                            }
                        }
                    }
                    let mut cu = CursorUpdate::position(x, y, true);
                    cu.shape = shape;
                    cu
                })
            } else {
                None
            };

            let pts_us = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_micros() as u64)
                .unwrap_or(0);

            let frame = CapturedFrame {
                pts_us,
                size: Resolution::new(self.capture_w as u32, self.capture_h as u32),
                format: PixelFormat::Bgra8,
                damage,
                move_rects: SmallVec::new(),
                surface,
                cursor,
            };
            Ok(Some(frame))
        })();

        self.conn = Some(conn);
        self.damage_rects = damage_rects;
        self.first_frame = false;
        result
    }

    fn stop(&mut self) -> Result<()> {
        if let Some(conn) = self.conn.take() {
            let _ = xdamage::destroy(&conn, self.damage_id);
            let _ = conn.flush();
        }
        self.started = false;
        self.first_frame = false;
        Ok(())
    }
}

/// Geometry for a selected RandR output: (x, y, width, height).
fn selected_display_geometry(
    conn: &RustConnection,
    root: u32,
    requested: u32,
) -> Option<(u16, u16, u16, u16)> {
    use x11rb::protocol::randr;
    let resources = randr::get_screen_resources_current(conn, root)
        .ok()?
        .reply()
        .ok()?;
    let mut chosen: Option<u32> = None;
    if requested != 0 && resources.outputs.contains(&requested) {
        chosen = Some(requested);
    } else {
        for &output in &resources.outputs {
            if let Some(info) = randr::get_output_info(conn, output, resources.config_timestamp)
                .ok()
                .and_then(|c| c.reply().ok())
            {
                if info.connection == randr::Connection::CONNECTED && info.crtc != 0 {
                    chosen = Some(output);
                    break;
                }
            }
        }
    }
    let output = chosen?;
    let info = randr::get_output_info(conn, output, resources.config_timestamp)
        .ok()?
        .reply()
        .ok()?;
    if info.crtc == 0 {
        return None;
    }
    let crtc = randr::get_crtc_info(conn, info.crtc, resources.config_timestamp)
        .ok()?
        .reply()
        .ok()?;
    if crtc.width == 0 || crtc.height == 0 {
        return None;
    }
    Some((crtc.x as u16, crtc.y as u16, crtc.width, crtc.height))
}

/// Enumerate RandR outputs.
///
/// # Examples
///
/// ```ignore
/// let displays = sr_capture_linux::x11::list_displays().unwrap_or_default();
/// let _ = displays.len();
/// ```
pub fn list_displays() -> sr_core::Result<Vec<crate::DisplayInfo>> {
    use x11rb::protocol::randr;
    let (conn, screen_num) =
        x11rb::connect(None).map_err(|e| Error::platform(format!("x11 connect: {e}")))?;
    let setup = conn.setup();
    if screen_num >= setup.roots.len() {
        return Err(Error::platform("invalid screen index"));
    }
    let root = setup.roots[screen_num].root;
    let screen_w = setup.roots[screen_num].width_in_pixels as u32;
    let screen_h = setup.roots[screen_num].height_in_pixels as u32;
    let primary = randr::get_output_primary(&conn, root)
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|r| r.output)
        .unwrap_or(0);
    let mut displays = Vec::new();
    if let Ok(cookie) = randr::get_screen_resources_current(&conn, root) {
        if let Ok(resources) = cookie.reply() {
            for &output in &resources.outputs {
                if let Some(info) =
                    randr::get_output_info(&conn, output, resources.config_timestamp)
                        .ok()
                        .and_then(|c| c.reply().ok())
                {
                    if info.connection != randr::Connection::CONNECTED || info.crtc == 0 {
                        continue;
                    }
                    if let Some(crtc) =
                        randr::get_crtc_info(&conn, info.crtc, resources.config_timestamp)
                            .ok()
                            .and_then(|c| c.reply().ok())
                    {
                        if crtc.width == 0 || crtc.height == 0 {
                            continue;
                        }
                        displays.push(crate::DisplayInfo {
                            id: output,
                            name: String::from_utf8_lossy(&info.name).to_string(),
                            x: crtc.x as i32,
                            y: crtc.y as i32,
                            width: crtc.width as u32,
                            height: crtc.height as u32,
                            refresh_hz: 0,
                            primary: output == primary,
                        });
                    }
                }
            }
        }
    }
    if displays.is_empty() {
        displays.push(crate::DisplayInfo {
            id: 0,
            name: "default".to_string(),
            x: 0,
            y: 0,
            width: screen_w,
            height: screen_h,
            refresh_hz: 0,
            primary: true,
        });
    }
    Ok(displays)
}

#[cfg(test)]
mod state_tests {
    use super::*;
    use crate::backend::Backend;

    #[test]
    fn not_started_errors() {
        let mut b = X11Backend::new();
        assert!(b.next_frame(std::time::Duration::from_millis(1)).is_err());
        assert!(b.stop().is_ok());
    }

    #[test]
    fn default_and_caps() {
        let b = X11Backend::new();
        let c = b.caps();
        assert_eq!(b.kind(), crate::backend::BackendKind::X11);
        assert_eq!(b.name(), "x11");
        assert_eq!(c.backend, "x11");
        assert!(c.damage);
        assert!(c.cursor);
        assert!(!c.zero_copy);
    }

    #[test]
    fn default_trait_matches_new() {
        let a = X11Backend::default();
        let b = X11Backend::new();
        assert_eq!(a.kind(), b.kind());
    }

    #[test]
    fn invalid_config_rejected() {
        let mut b = X11Backend::new();
        let cfg = CaptureConfig {
            fps: 0,
            ..CaptureConfig::default()
        };
        assert!(b.start(&cfg).is_err());
    }
}

#[cfg(test)]
mod runtime_tests {
    use super::*;
    use crate::backend::Backend;

    #[test]
    #[ignore = "requires an X11 display; run with cargo test -p sr-capture-linux -- --ignored"]
    fn list_displays_does_not_panic() {
        let _ = list_displays();
    }

    #[test]
    #[ignore = "requires an X11 display; run with cargo test -p sr-capture-linux -- --ignored"]
    fn start_and_stop_roundtrip() {
        let mut b = X11Backend::new();
        let cfg = CaptureConfig::default();
        if b.start(&cfg).is_ok() {
            let _ = b.next_frame(std::time::Duration::from_millis(10));
            assert!(b.stop().is_ok());
        }
    }
}

#[cfg(test)]
mod idle_tests {
    use super::*;
    use crate::backend::Backend;
    use std::time::{Duration, Instant};

    #[test]
    #[ignore = "requires an X11 display; run with cargo test -p sr-capture-linux -- --ignored"]
    fn next_frame_blocks_when_idle() {
        let mut backend = X11Backend::new();
        let cfg = CaptureConfig::default();
        if backend.start(&cfg).is_err() {
            return;
        }
        // First call delivers the initial frame.
        let _ = backend.next_frame(Duration::from_millis(100));
        let start = Instant::now();
        let result = backend.next_frame(Duration::from_millis(120));
        let elapsed = start.elapsed();
        let _ = backend.stop();
        assert!(
            elapsed >= Duration::from_millis(90),
            "idle next_frame returned too early: {elapsed:?}"
        );
        assert!(
            matches!(result, Ok(None)),
            "expected Ok(None), got {result:?}"
        );
    }
}
