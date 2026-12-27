//! KMS/DRM capture backend (Linux only).
//!
//! Captures the currently displayed framebuffer of a DRM device by reading the
//! CRTC's framebuffer and exporting its GEM handles as DMA-BUF file descriptors.
//! Requires access to `/dev/dri/card*` (usually root or the `video` group).

use std::fs::{File, OpenOptions};
use std::os::fd::IntoRawFd;
use std::os::unix::io::{AsFd, BorrowedFd};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use drm::control::{self, Device as ControlDevice};
use drm::{Device as DrmDevice, VblankWaitFlags, VblankWaitTarget};
use smallvec::SmallVec;
use sr_core::{
    CaptureCaps, CaptureConfig, CapturedFrame, CursorMode, CursorUpdate, Error, NativeSurface,
    PixelFormat, Rect, Resolution, Result,
};

use crate::backend::Backend;

use crate::{MAX_DIM, MAX_FRAME_BYTES};
struct Card(File);

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl DrmDevice for Card {}
impl ControlDevice for Card {}

/// KMS/DRM capture backend.
///
/// # Examples
///
/// ```ignore
/// use sr_capture_linux::KmsBackend;
/// let b = KmsBackend::new();
/// ```
pub struct KmsBackend {
    card: Option<Card>,
    width: u32,
    height: u32,
    cursor_mode: CursorMode,
    started: bool,
    first_frame: bool,
    last_fb: u32,
    display_id: u32,
}

impl KmsBackend {
    /// Create a new KMS backend.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// use sr_capture_linux::KmsBackend;
    /// let b = KmsBackend::new();
    /// ```
    pub fn new() -> Self {
        KmsBackend {
            card: None,
            width: 0,
            height: 0,
            cursor_mode: CursorMode::Separate,
            started: false,
            first_frame: true,
            last_fb: 0,
            display_id: 0,
        }
    }
}

impl Default for KmsBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl KmsBackend {
    fn open_card() -> Option<Card> {
        for i in 0..8 {
            let path = format!("/dev/dri/card{}", i);
            if let Ok(f) = OpenOptions::new().read(true).write(true).open(&path) {
                return Some(Card(f));
            }
        }
        None
    }

    fn capture_one(&mut self, timeout: Duration) -> Result<Option<CapturedFrame>> {
        let card = self
            .card
            .as_ref()
            .ok_or_else(|| Error::closed("capture device lost"))?;
        let res = card
            .resource_handles()
            .map_err(|e| Error::platform(format!("resources: {e}")))?;

        // Find connected connectors and select the requested display.
        let mut connected: SmallVec<[control::connector::Handle; 4]> = SmallVec::new();
        for &ch in res.connectors() {
            if let Ok(info) = card.get_connector(ch, false) {
                if info.state() == control::connector::State::Connected {
                    connected.push(ch);
                }
            }
        }
        if connected.is_empty() {
            return Err(Error::platform("no connected connector"));
        }
        let selected = if self.display_id == 0 {
            0
        } else {
            connected
                .iter()
                .position(|&h| u32::from(h) == self.display_id)
                .unwrap_or(0)
        };
        let ch = connected[selected];
        let conn_info = card
            .get_connector(ch, false)
            .map_err(|e| Error::platform(format!("connector: {e}")))?;
        let enc_handle = conn_info
            .encoders()
            .first()
            .copied()
            .ok_or_else(|| Error::platform("no encoder"))?;
        let enc_info = card
            .get_encoder(enc_handle)
            .map_err(|e| Error::platform(format!("encoder: {e}")))?;
        let crtc_handle = enc_info.crtc().ok_or_else(|| Error::platform("no crtc"))?;
        let crtc_info = card
            .get_crtc(crtc_handle)
            .map_err(|e| Error::platform(format!("crtc: {e}")))?;
        let fb_handle = crtc_info
            .framebuffer()
            .ok_or_else(|| Error::platform("no framebuffer"))?;
        let fb_id = u32::from(fb_handle);

        if !self.first_frame && fb_id == self.last_fb {
            if timeout == Duration::ZERO {
                return Ok(None);
            }
            // Wait for the next vblank so we do not busy-loop, then report no frame.
            let _ = card.wait_vblank(
                VblankWaitTarget::Relative(1),
                VblankWaitFlags::empty(),
                0,
                0,
            );
            return Ok(None);
        }

        // Read the new framebuffer immediately. Do not wait for a vblank here:
        // waiting would add up to one frame period to glass-to-glass latency.

        let planar = card
            .get_planar_framebuffer(fb_handle)
            .map_err(|e| Error::platform(format!("get_planar_fb: {e}")))?;
        let (width, height) = planar.size();
        let pitches = planar.pitches();
        let offsets = planar.offsets();
        let buffers = planar.buffers();

        // Validate dimensions from the kernel before using them.
        if width == 0 || height == 0 || width > MAX_DIM || height > MAX_DIM {
            return Err(Error::platform("invalid framebuffer dimensions"));
        }
        let pixel_bytes = (width as usize)
            .checked_mul(height as usize)
            .and_then(|p| p.checked_mul(4))
            .ok_or_else(|| Error::platform("framebuffer size overflow"))?;
        if pixel_bytes > MAX_FRAME_BYTES {
            return Err(Error::platform("framebuffer too large"));
        }

        if pitches.len() != buffers.len() || offsets.len() != buffers.len() {
            return Err(Error::platform("framebuffer plane metadata mismatch"));
        }
        let mut fds: SmallVec<[i32; 4]> = SmallVec::new();
        let mut strides: SmallVec<[u32; 4]> = SmallVec::new();
        let mut offs: SmallVec<[u32; 4]> = SmallVec::new();
        for (i, buf) in buffers.iter().enumerate() {
            if let Some(handle) = buf {
                let primed = match card.buffer_to_prime_fd(*handle, drm::CLOEXEC | drm::RDWR) {
                    Ok(fd) => fd,
                    Err(e) => {
                        for &old in &fds {
                            // SAFETY: close a file descriptor we own.
                            unsafe { libc::close(old) };
                        }
                        return Err(Error::platform(format!("prime: {e}")));
                    }
                };
                fds.push(primed.into_raw_fd());
                strides.push(pitches[i]);
                offs.push(offsets[i]);
            }
        }
        if fds.is_empty() {
            // No fds were pushed, so there is nothing to close.
            return Err(Error::platform("no planes"));
        }
        let modifier = planar.modifier().map(u64::from).unwrap_or(0);
        let surface = NativeSurface::DmaBuf(
            sr_core::DmaBufSurface::from_raw(
                &fds,
                &offs,
                &strides,
                modifier,
                width,
                height,
                PixelFormat::Bgra8,
            )
            .ok_or_else(|| {
                for &old in &fds {
                    // SAFETY: close a file descriptor we own.
                    unsafe { libc::close(old) };
                }
                Error::platform("bad dmabuf")
            })?,
        );

        self.width = width;
        self.height = height;
        self.last_fb = fb_id;
        self.first_frame = false;

        let cursor = if self.cursor_mode == CursorMode::Separate {
            cursor_position(card, crtc_handle, width, height)
                .map(|(x, y)| CursorUpdate::position(x, y, true))
        } else {
            None
        };

        let pts_us = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_micros() as u64)
            .unwrap_or(0);
        // KMS has no damage tracking; report the whole frame as damaged so
        // downstream dirty-rect paths see a consistent full-frame rect.
        let mut damage: SmallVec<[Rect; 4]> = SmallVec::new();
        damage.push(Rect::new(0, 0, width, height));
        let frame = CapturedFrame {
            pts_us,
            size: Resolution::new(width, height),
            format: PixelFormat::Bgra8,
            damage,
            move_rects: SmallVec::new(),
            surface,
            cursor,
        };
        Ok(Some(frame))
    }
}

/// Best-effort cursor position from a KMS cursor plane, normalized to
/// `0..=65535`. Returns `None` when no cursor plane is attached.
fn cursor_position(
    card: &Card,
    crtc_handle: control::crtc::Handle,
    width: u32,
    height: u32,
) -> Option<(u16, u16)> {
    let plane_handles = card.plane_handles().ok()?;
    for ph in plane_handles {
        let info = card.get_plane(ph).ok()?;
        if info.crtc() != Some(crtc_handle) {
            continue;
        }
        let props = card.get_properties(ph).ok()?;
        let hashmap = props.as_hashmap(card).ok()?;
        let type_prop = match hashmap.get("type") {
            Some(p) => p,
            None => continue,
        };
        let (ids, vals) = props.as_props_and_values();
        let type_idx = match ids.iter().position(|h| *h == type_prop.handle()) {
            Some(i) => i,
            None => continue,
        };
        let type_val = *vals.get(type_idx).unwrap_or(&0) as u32;
        if type_val != control::PlaneType::Cursor as u32 {
            continue;
        }
        let cx_prop = match hashmap.get("CRTC_X") {
            Some(p) => p,
            None => continue,
        };
        let cy_prop = match hashmap.get("CRTC_Y") {
            Some(p) => p,
            None => continue,
        };
        let xi = match ids.iter().position(|h| *h == cx_prop.handle()) {
            Some(i) => i,
            None => continue,
        };
        let yi = match ids.iter().position(|h| *h == cy_prop.handle()) {
            Some(i) => i,
            None => continue,
        };
        let cx = *vals.get(xi).unwrap_or(&0) as i32;
        let cy = *vals.get(yi).unwrap_or(&0) as i32;
        return Some(crate::cursor::normalize(cx, cy, width, height));
    }
    None
}

/// Enumerate connected DRM connectors.
///
/// # Examples
///
/// ```ignore
/// let displays = sr_capture_linux::kms::list_displays().unwrap_or_default();
/// ```
pub fn list_displays() -> sr_core::Result<Vec<crate::DisplayInfo>> {
    let card = KmsBackend::open_card().ok_or_else(|| Error::platform("no dri card"))?;
    let res = card
        .resource_handles()
        .map_err(|e| Error::platform(format!("resources: {e}")))?;
    let mut displays = Vec::new();
    let mut primary = true;
    for &ch in res.connectors() {
        if let Ok(info) = card.get_connector(ch, false) {
            if info.state() != control::connector::State::Connected {
                continue;
            }
            let mut width = 0u32;
            let mut height = 0u32;
            let mut refresh = 0u32;
            for &eh in info.encoders() {
                if let Ok(enc) = card.get_encoder(eh) {
                    if let Some(crtc_handle) = enc.crtc() {
                        if let Ok(crtc) = card.get_crtc(crtc_handle) {
                            if let Some(mode) = crtc.mode() {
                                let (w, h) = mode.size();
                                width = w as u32;
                                height = h as u32;
                                refresh = mode.vrefresh();
                            }
                        }
                    }
                }
                if width != 0 {
                    break;
                }
            }
            displays.push(crate::DisplayInfo {
                id: u32::from(ch),
                name: format!("{:?}-{}", info.interface(), info.interface_id()),
                x: 0,
                y: 0,
                width,
                height,
                refresh_hz: refresh,
                primary,
            });
            primary = false;
        }
    }
    if displays.is_empty() {
        return Err(Error::platform("no connected connectors"));
    }
    Ok(displays)
}

impl Backend for KmsBackend {
    fn kind(&self) -> crate::backend::BackendKind {
        crate::backend::BackendKind::Kms
    }
    fn name(&self) -> &'static str {
        "kms"
    }
    fn caps(&self) -> CaptureCaps {
        CaptureCaps {
            backend: "kms",
            max_width: 0,
            max_height: 0,
            formats: vec![PixelFormat::Bgra8],
            zero_copy: true,
            damage: false,
            cursor: true,
            audio: false,
        }
    }
    fn start(&mut self, config: &CaptureConfig) -> Result<()> {
        if self.started {
            return Err(Error::invalid_state("already started"));
        }
        config.validate()?;
        let card = Self::open_card().ok_or_else(|| Error::platform("no dri card"))?;
        self.card = Some(card);
        self.cursor_mode = config.cursor;
        self.display_id = config.display_id.unwrap_or(0);
        self.started = true;
        self.first_frame = true;
        self.last_fb = 0;
        Ok(())
    }
    fn next_frame(&mut self, timeout: Duration) -> Result<Option<CapturedFrame>> {
        if !self.started {
            return Err(Error::invalid_state("not started"));
        }
        match self.capture_one(timeout) {
            Ok(f) => Ok(f),
            Err(e) => {
                // Return immediately; let the host decide retry/backoff.
                Err(e)
            }
        }
    }
    fn stop(&mut self) -> Result<()> {
        self.card = None;
        self.started = false;
        self.first_frame = false;
        Ok(())
    }
}

#[cfg(test)]
mod state_tests {
    use super::*;
    use crate::backend::Backend;

    #[test]
    fn not_started_errors() {
        let mut b = KmsBackend::new();
        assert!(b.next_frame(std::time::Duration::from_millis(1)).is_err());
        assert!(b.stop().is_ok());
    }

    #[test]
    fn double_start_rejected() {
        let mut b = KmsBackend::new();
        // start may fail without hardware; if it fails, just ensure error.
        let cfg = CaptureConfig::default();
        if b.start(&cfg).is_ok() {
            assert!(b.start(&cfg).is_err());
            let _ = b.stop();
        }
    }

    #[test]
    fn invalid_config_rejected() {
        let mut b = KmsBackend::new();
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
    #[ignore = "requires a DRM device; run with cargo test -p sr-capture-linux -- --ignored"]
    fn list_displays_does_not_panic() {
        let _ = list_displays();
    }

    #[test]
    #[ignore = "requires a DRM device; run with cargo test -p sr-capture-linux -- --ignored"]
    fn start_and_stop_roundtrip() {
        let mut b = KmsBackend::new();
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
    fn default_and_caps() {
        let b = KmsBackend::new();
        let c = b.caps();
        assert_eq!(b.kind(), crate::backend::BackendKind::Kms);
        assert_eq!(b.name(), "kms");
        assert_eq!(c.backend, "kms");
        assert!(c.zero_copy);
        assert!(!c.damage);
    }

    #[test]
    fn default_trait_matches_new() {
        let a = KmsBackend::default();
        let b = KmsBackend::new();
        assert_eq!(a.kind(), b.kind());
    }

    #[test]
    #[ignore = "requires a DRM device; run with cargo test -p sr-capture-linux -- --ignored"]
    fn next_frame_blocks_when_idle() {
        let mut backend = KmsBackend::new();
        let cfg = CaptureConfig::default();
        if backend.start(&cfg).is_err() {
            return;
        }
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
