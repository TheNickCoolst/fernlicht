//! Linux screen capture (PipeWire portal / KMS / X11).
//!
//! On Linux this crate provides `default_capturer` returning a `LinuxCapturer`
//! that picks the best available backend:
//!
//! - `X11` when `DISPLAY` is set (functional: XDamage + GetImage/XShm).
//! - `Wayland` when `WAYLAND_DISPLAY` is set (portal handshake; frame capture
//!   still pending).
//! - `Kms` otherwise (DRM/KMS framebuffer export as DMA-BUF).
//!
//! On other operating systems the crate compiles to an empty API (only the pure
//! `damage` and `cursor` helpers are available).
//!
//! # Design
//!
//! - Backends implement the internal `Backend` trait and are selected at
//!   construction time by `default_capturer`.
//! - `LinuxCapturer` wraps a `Box<dyn Backend>` and implements
//!   `sr_core::Capturer`.
//! - Frames are `sr_core::CapturedFrame` with `NativeSurface::Cpu` (X11) or
//!   `NativeSurface::DmaBuf` (KMS).
//!
//! # Data flow
//!
//! 1. Host calls `start(&CaptureConfig)`.
//! 2. `next_frame(timeout)` blocks on an OS wait primitive until damage or
//!    timeout, then returns one `CapturedFrame`.
//! 3. `stop()` tears down connections and shared memory.
//!
//! # Threading
//!
//! The capturer is `Send` and moved to the capture thread by the host. Only one
//! thread uses it at a time.
//!
//! # Invariants
//!
//! - No busy polling: idle capture blocks on `poll(2)` (X11) or vblank (KMS).
//! - No per-frame heap allocation on the hot path where avoidable (reused
//!   buffers).
//! - Dimensions and regions are validated and capped before allocation.
//!
//! # Limitations
//!
//! - Wayland frame capture is not yet wired (returns `Unsupported`).
//! - KMS requires access to `/dev/dri/card*`.

pub mod cursor;
pub mod damage;

#[cfg(target_os = "linux")]
mod backend;
#[cfg(target_os = "linux")]
mod capturer;
#[cfg(target_os = "linux")]
mod kms;
#[cfg(target_os = "linux")]
pub mod pipewire;
#[cfg(target_os = "linux")]
pub mod wayland;
#[cfg(target_os = "linux")]
mod x11;

#[cfg(target_os = "linux")]
pub use backend::BackendKind;
#[cfg(target_os = "linux")]
pub use capturer::LinuxCapturer;
#[cfg(target_os = "linux")]
pub use kms::KmsBackend;
#[cfg(target_os = "linux")]
pub use wayland::WaylandBackend;

#[cfg(target_os = "linux")]
pub(crate) const MAX_DIM: u32 = 16384;
#[cfg(target_os = "linux")]
pub(crate) const MAX_FRAME_BYTES: usize = 256 * 1024 * 1024;

#[cfg(target_os = "linux")]
/// Description of one display/monitor.
///
/// # Examples
///
/// ```
/// use sr_capture_linux::DisplayInfo;
/// let d = DisplayInfo {
///     id: 1,
///     name: "a".into(),
///     x: 0,
///     y: 0,
///     width: 10,
///     height: 10,
///     refresh_hz: 60,
///     primary: true,
/// };
/// assert_eq!(d.width, 10);
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayInfo {
    /// Platform display id.
    pub id: u32,
    /// Human-readable name.
    pub name: String,
    /// Left offset in the global coordinate space.
    pub x: i32,
    /// Top offset in the global coordinate space.
    pub y: i32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Vertical refresh rate in hertz (0 if unknown).
    pub refresh_hz: u32,
    /// True for the primary display.
    pub primary: bool,
}

#[cfg(target_os = "linux")]
/// Enumerate displays using the default backend selection.
///
/// # Examples
///
/// ```ignore
/// let displays = sr_capture_linux::list_displays().unwrap_or_default();
/// assert!(displays.is_empty() || !displays[0].name.is_empty());
/// ```
pub fn list_displays() -> sr_core::Result<Vec<DisplayInfo>> {
    if std::env::var_os("DISPLAY").is_some() {
        crate::x11::list_displays()
    } else if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        crate::wayland::list_displays()
    } else {
        crate::kms::list_displays()
    }
}

#[cfg(target_os = "linux")]
/// Return the size of the first available display, if any.
///
/// Convenience for host integration code that needs the monitor resolution.
///
/// # Examples
///
/// ```ignore
/// let _ = sr_capture_linux::default_display_size();
/// ```
pub fn default_display_size() -> Option<(u32, u32)> {
    let displays = list_displays().ok()?;
    let d = displays.first()?;
    Some((d.width, d.height))
}

#[cfg(target_os = "linux")]
/// Pick a display index by id (0 means the first display).
///
/// # Examples
///
/// ```
/// use sr_capture_linux::{DisplayInfo, select_display};
/// let displays = vec![];
/// assert_eq!(select_display(&displays, 1), None);
/// ```
#[inline]
pub fn select_display(displays: &[DisplayInfo], requested: u32) -> Option<usize> {
    if displays.is_empty() {
        return None;
    }
    if requested == 0 {
        return Some(0);
    }
    displays.iter().position(|d| d.id == requested).or(Some(0))
}

#[cfg(target_os = "linux")]
/// Suggest a capture frame rate from display refresh rates.
///
/// Returns the lowest known refresh rate, or 60 when unknown.
///
/// # Examples
///
/// ```
/// use sr_capture_linux::{DisplayInfo, preferred_fps};
/// let displays = vec![DisplayInfo { id: 1, name: "a".into(), x: 0, y: 0, width: 10, height: 10, refresh_hz: 144, primary: true }];
/// assert_eq!(preferred_fps(&displays), 144);
/// ```
#[inline]
pub fn preferred_fps(displays: &[DisplayInfo]) -> u32 {
    let mut best = 0u32;
    for d in displays {
        if d.refresh_hz > 0 && (best == 0 || d.refresh_hz < best) {
            best = d.refresh_hz;
        }
    }
    if best == 0 {
        60
    } else {
        best
    }
}

#[cfg(target_os = "linux")]
/// Create the default capturer for this machine.
///
/// # Examples
///
/// ```ignore
/// let c = sr_capture_linux::default_capturer();
/// let _ = c.caps();
/// ```
pub fn default_capturer() -> LinuxCapturer {
    capturer::default_capturer()
}

// Re-export the core types this crate's helpers operate on.
pub use sr_core::Capturer;
pub use sr_core::CursorMode;
pub use sr_core::CursorShape;
pub use sr_core::CursorUpdate;
pub use sr_core::NativeSurface;
pub use sr_core::PixelFormat;
pub use sr_core::Rect;
pub use sr_core::Resolution;

#[cfg(test)]
#[cfg(target_os = "linux")]
mod display_tests {
    use super::*;

    #[test]
    fn select_display_prefers_requested() {
        let displays = vec![
            DisplayInfo {
                id: 1,
                name: "a".into(),
                x: 0,
                y: 0,
                width: 10,
                height: 10,
                refresh_hz: 60,
                primary: true,
            },
            DisplayInfo {
                id: 2,
                name: "b".into(),
                x: 0,
                y: 0,
                width: 10,
                height: 10,
                refresh_hz: 0,
                primary: false,
            },
        ];
        assert_eq!(select_display(&displays, 0), Some(0));
        assert_eq!(select_display(&displays, 2), Some(1));
        assert_eq!(select_display(&displays, 999), Some(0));
        assert_eq!(select_display(&[], 1), None);
    }

    #[test]
    fn preferred_fps_picks_lowest() {
        let displays = vec![
            DisplayInfo {
                id: 1,
                name: "a".into(),
                x: 0,
                y: 0,
                width: 10,
                height: 10,
                refresh_hz: 144,
                primary: true,
            },
            DisplayInfo {
                id: 2,
                name: "b".into(),
                x: 0,
                y: 0,
                width: 10,
                height: 10,
                refresh_hz: 60,
                primary: false,
            },
        ];
        assert_eq!(preferred_fps(&displays), 60);
        assert_eq!(preferred_fps(&[]), 60);
    }

    #[test]
    fn display_info_equality_and_clone() {
        let a = DisplayInfo {
            id: 7,
            name: "x".into(),
            x: 1,
            y: 2,
            width: 3,
            height: 4,
            refresh_hz: 5,
            primary: false,
        };
        let b = a.clone();
        assert_eq!(a, b);
        assert!(format!("{a:?}").contains("DisplayInfo"));
    }

    #[test]
    fn select_display_fallback_for_missing() {
        let displays = vec![DisplayInfo {
            id: 1,
            name: "a".into(),
            x: 0,
            y: 0,
            width: 10,
            height: 10,
            refresh_hz: 60,
            primary: true,
        }];
        assert_eq!(select_display(&displays, 42), Some(0));
        assert_eq!(select_display(&[], 0), None);
    }

    #[test]
    fn preferred_fps_ignores_zero_refresh() {
        let displays = vec![DisplayInfo {
            id: 1,
            name: "a".into(),
            x: 0,
            y: 0,
            width: 10,
            height: 10,
            refresh_hz: 0,
            primary: true,
        }];
        assert_eq!(preferred_fps(&displays), 60);
    }
}
